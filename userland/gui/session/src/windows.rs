//! The session-side composition of served application windows
//! (`plans/APPWIN.md` AW3).
//!
//! [`SessionWindows`] owns the session's window bookkeeping — the map
//! between the window channel's session-minted ids and the compositor's
//! [`WindowId`]s, plus each window's persistent content surface — and
//! [`ShellWindowHost`] is the [`WindowHost`] bridge the
//! `tairix_window::WindowServer` drives: an accepted `Create` opens a
//! desktop window (cascaded, focused, listed on the taskbar), a
//! validated `Present` converts exactly the damaged pixels of the app's
//! shared frame into the window's surface, and a `Close` (or a dead
//! client's teardown) removes the window and its task entry.
//!
//! The engine has already validated everything that reaches this bridge
//! (ownership, frame bounds, damage-in-surface); the bridge still
//! indexes fail-closed and refuses rather than guesses when a record and
//! its frame disagree.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::desktop::{DesktopInfo, DesktopText, Motion};
use tairix_abi::driver::display::{DamageList, DamageRect, DisplayMode};
use tairix_abi::input::KeyInput;
use tairix_abi::window_ipc::LandingStep;
use tairix_abi::window_ipc::{
    encode_screensaver_reply, AppBar, AppMenu, ClipboardHeld, ClipboardKind, CursorShape,
    DialogModality, DragItems, DropOperation, HandOverApplication, HandOverDocument,
    HandOverOutcome, HandOverTarget, KeyboardMode, LayerDepth, MenuRefusal, OfferedItem,
    PickPurpose, PointerAction, PreviewSubject, ScrollAxis, ScrollBars, ScrollRequest, StackPlace,
    SystemTask, TerrainPlate, ToolOver, WindowEvent, WindowFurniture, WindowRegion, WindowView,
    MENU_OPEN_REVISION, WINDOW_SCREENSAVER_REPLY_MAX,
};
use tairix_abi::window_ipc::{AppMenuItemId, AttachedOn, MenuAnchor, MenuChild, MenuOwner};
use tairix_abi::window_ipc::{
    HostedDrag, HostedDragLook, HostedDragOver, HostedPicture, HostedSlot,
};
use tairix_abi::{AppIdentity as AttestedApp, BundleId, Errno, ProcId};
use tairix_browse::DirectorySource;
use tairix_controls::{
    ChainModel, ChainRow, MenuItem, PlatePlacement, RowIcon, WindowSizeState, INFO_ROW_LABEL,
};
use tairix_display::{winframe, FrameRing, OnScreen, SharedFrame};
use tairix_icon::{ArtworkOutcome, IconKind, IconRequest};
use tairix_input::wire::modifiers_to_abi;
use tairix_log::{EventId, Field, FieldValue};
use tairix_theme::CursorKind;
use tairix_wallpaper::DesktopSettings;
use tairix_window::{
    Activation, AlertOpen, AttachedSpec, AuthoriseFor, ClientRegion, CursorSetName, DialogSpec,
    HandOverDesk, HostedAsk, OpenEntry, PlacedFile, PreviewSize, ToolSpec, UnderDrag,
    WallpaperName, WindowHost,
};

use crate::documents::{self, before, DocumentsAsk, DocumentsFolders};
use crate::launch::{
    open_entry, resolve_launch, DocumentAuthority, DocumentRelay, Launch, LaunchHost, LaunchTarget,
};
use crate::riscos::{self as registry, LaunchAsk, RiscOsHost};
use tairix_taskbar::menu::{about_sheet, app_menu, hosted_about_sheet};
use tairix_taskbar::MenuSubject;
use tairix_window::WindowSizing;
use tairix_wm::{
    Color, Compositor, CursorHint, InputResponse, Pixel, Placement, Point, Rect, Reframed, Region,
    Surface, Window, WindowControlKind, WindowFrame, WindowId,
};

use crate::alert::{alert_title, app_speaker, dialog_title, Alerts, Speaker, ALERT_ARM_NS};
use crate::apps::{AppBarBridge, AppGroup, BundleIndex};
use crate::clipboard::ClipboardService;
use crate::confirm::ConfirmPrompt;
use crate::elevate::{AuthoriseDesk, AuthorisePrompt};
use crate::hold::{is_press, reaches_held_window, Hold, Holds};
use crate::layer::{
    apply_participation, clamped_origin, fits_layer_bound, stack_at_depth, terrain_into,
    LayerDecision, LayerState, LayerSurface,
};
use crate::lock::ScreenLock;
use crate::menu::{self, ChainGeometry, ChainOwner, GiftRefused, MenuChain, ModelRefused};
use crate::picker::{PickAsk, PickId, PickSources, PickerSlot, SessionPicker};
use crate::resolution::ResolutionPrompt;
use crate::saver::SaverCatalog;
use crate::session::DesktopSession;
use crate::shell::DesktopShell;
use crate::tip::TipSource;
use crate::wallpaper::WallpaperService;

/// Event id of the one-shot announcement that a served window's first
/// painted frame reached the display, in the desktop session's reserved
/// range (`DESKTOP_SESSION_RANGE_START`).
///
/// The session is the only component that knows this: an application learns
/// that its present was *accepted*, and the compositor that a frame was
/// *composed*, but only the session sees a composed frame carrying that
/// window reach the display. So "the window is visible" is announced here or
/// nowhere, and anything else asking the question — a user diagnosing an
/// application that launched but showed nothing, the icon-bar QEMU vertical
/// deciding when the screen is worth reading — reads this one record.
///
/// The frame it speaks for is one the desktop has finished drawing, as are
/// those of [`WINDOW_RETITLED`] and [`WINDOW_SIZED`]: every title glyph
/// fetched and every shadow still ([`SessionWindows::report_on_screen`]).
pub const WINDOW_SHOWN: EventId = EventId(20_003);

/// The exact message [`WINDOW_SHOWN`] is emitted with. A log consumer
/// matches on this constant rather than on a copy of its text.
pub const WINDOW_SHOWN_MESSAGE: &str = "served window first frame on screen";

/// Event id of the record that a served window has left the desktop, in the
/// desktop session's reserved range: the window manager has let it go, so it
/// takes no more input and no frame composed from then on draws it.
///
/// The counterpart of [`WINDOW_SHOWN`]. An application that closes a window
/// forgets it at once, but input keeps landing on the window until the
/// session serves the close, so only the session can say it has gone.
pub const WINDOW_CLOSED: EventId = EventId(20_053);

/// The exact message [`WINDOW_CLOSED`] is emitted with. A log consumer
/// matches on this constant rather than on a copy of its text.
pub const WINDOW_CLOSED_MESSAGE: &str = "served window closed";

/// Event id of the announcement that a served window, already on screen, is
/// on screen wearing the new title its application gave it, in the desktop
/// session's reserved range.
///
/// [`WINDOW_SHOWN`] speaks for a window's first frame only. The title bar is
/// the session's own furniture, so the session alone knows when a retitle has
/// been drawn — and because an application's requests are served in order, a
/// frame carrying the new title also carries every frame the application
/// presented before asking for it.
pub const WINDOW_RETITLED: EventId = EventId(20_016);

/// The exact message [`WINDOW_RETITLED`] is emitted with. A log consumer
/// matches on this constant rather than on a copy of its text.
pub const WINDOW_RETITLED_MESSAGE: &str = "served window title on screen";

/// Event id of the announcement that a served window is on screen at the
/// size state it was just given, in the desktop session's reserved range.
///
/// The window manager applies a size state and the application answers with
/// a frame at the new extent; only the session sees the two meet on the
/// display. The record names the state, the extent, and how the frame reached
/// the display.
pub const WINDOW_SIZED: EventId = EventId(20_018);

/// The exact message [`WINDOW_SIZED`] is emitted with. A log consumer matches
/// on this constant rather than on a copy of its text.
pub const WINDOW_SIZED_MESSAGE: &str = "served window on screen at its new size";

/// Event id of an application's request to bring its own window forward,
/// refused: the seat was held, or the keyboard had moved since anything the
/// user did let it.
pub const RAISE_REFUSED: EventId = EventId(20_020);

/// The exact message [`RAISE_REFUSED`] is emitted with.
pub const RAISE_REFUSED_MESSAGE: &str = "window raise refused";

/// Event id of an application's request to put its own window against
/// another of its own, refused because it would bring the window over
/// another application's.
pub const RESTACK_REFUSED: EventId = EventId(20_049);

/// The exact message [`RESTACK_REFUSED`] is emitted with.
pub const RESTACK_REFUSED_MESSAGE: &str = "window restack refused";

/// Event id of an application's request for an attached window, refused
/// because its signed manifest does not declare it hosts a foreign desktop.
pub const ATTACHED_REFUSED: EventId = EventId(20_050);

/// The exact message [`ATTACHED_REFUSED`] is emitted with.
pub const ATTACHED_REFUSED_MESSAGE: &str = "attached window refused";

/// Event id of an application's request for an icon-bar slot for an
/// application it hosts, refused because its signed manifest does not
/// declare it hosts a foreign desktop.
pub const HOSTED_SLOT_REFUSED: EventId = EventId(20_051);

/// The exact message [`HOSTED_SLOT_REFUSED`] is emitted with.
pub const HOSTED_SLOT_REFUSED_MESSAGE: &str = "hosted slot refused";

/// Event id of an application's menu with a row that states no function or
/// gives its child, refused because its signed manifest does not declare it
/// hosts a foreign desktop.
pub const HOSTED_MENU_REFUSED: EventId = EventId(20_052);

/// The exact message [`HOSTED_MENU_REFUSED`] is emitted with.
pub const HOSTED_MENU_REFUSED_MESSAGE: &str = "hosted menu refused";

/// Event id of a guest's drag an application asked carried, refused because
/// its signed manifest does not declare it hosts a foreign desktop.
pub const HOSTED_DRAG_REFUSED: EventId = EventId(20_059);

/// The exact message [`HOSTED_DRAG_REFUSED`] is emitted with.
pub const HOSTED_DRAG_REFUSED_MESSAGE: &str = "hosted drag refused";

/// Event id of an application's request to open a window at a place of its
/// asking, refused because its signed manifest does not declare it hosts a
/// foreign desktop.
pub const PLACEMENT_REFUSED: EventId = EventId(20_058);

/// The exact message [`PLACEMENT_REFUSED`] is emitted with.
pub const PLACEMENT_REFUSED_MESSAGE: &str = "window placement refused";

/// Event id of a hand-over that reached a running instance but may bring
/// nothing forward, because the user was neither working in the caller nor
/// had just made a gesture at it, or the seat was held.
pub const HAND_OVER_WITHHELD: EventId = EventId(20_021);

/// The exact message [`HAND_OVER_WITHHELD`] is emitted with.
pub const HAND_OVER_WITHHELD_MESSAGE: &str = "hand-over raise withheld";

/// Event id of an application's request to show the user where the document
/// behind one of its windows lives, refused: the window was not its own or
/// not the one the user works in, or the document could not be located.
pub const REVEAL_REFUSED: EventId = EventId(20_027);

/// The exact message [`REVEAL_REFUSED`] is emitted with.
pub const REVEAL_REFUSED_MESSAGE: &str = "document reveal refused";

/// Event id of the folder a window named for a save dropped on it, refused:
/// the window was not the caller's, its folder could not be reached, or no
/// save waits on that drop.
pub const SAVE_INTO_REFUSED: EventId = EventId(20_033);

/// The exact message [`SAVE_INTO_REFUSED`] is emitted with.
pub const SAVE_INTO_REFUSED_MESSAGE: &str = "dropped save's folder refused";

/// Event id of the folder a window named for a save dropped on it, taken: the
/// session saves the document there on the user's behalf.
pub const SAVE_INTO_TAKEN: EventId = EventId(20_034);

/// The exact message [`SAVE_INTO_TAKEN`] is emitted with.
pub const SAVE_INTO_TAKEN_MESSAGE: &str = "dropped save's folder taken";

/// Event id of an application's pick refused past a bound on the picks open:
/// the one its window may have, the most it may have or its one folder pick,
/// or the most the desktop shows together.
pub const PICK_REFUSED: EventId = EventId(20_041);

/// The exact message [`PICK_REFUSED`] is emitted with.
pub const PICK_REFUSED_MESSAGE: &str = "pick refused";

/// Why a pick past what the desktop shows together was refused.
const PICKS_SHOWN: &str = "the desktop shows as many picks as it may";

/// Event id of a window's presented frame the session could not show,
/// recorded once until the window next shows one: it keeps the pixels it had,
/// and the frame is tried again with the desktop's next frame.
pub const FRAME_REFUSED: EventId = EventId(20_035);

/// The exact message [`FRAME_REFUSED`] is emitted with.
pub const FRAME_REFUSED_MESSAGE: &str = "window frame not shown";

/// Event id of an application's own window brought forward with the keyboard
/// on its request: it is at the front of the stack, moved there or already
/// there, so what is pressed next lands on it.
pub const WINDOW_RAISED: EventId = EventId(20_022);

/// The exact message [`WINDOW_RAISED`] is emitted with.
pub const WINDOW_RAISED_MESSAGE: &str = "window raised on request";

/// The name [`WINDOW_SIZED`] records `state` under.
#[must_use]
pub const fn size_state_name(state: WindowSizeState) -> &'static str {
    match state {
        WindowSizeState::Restored => "restored",
        WindowSizeState::Maximized => "maximized",
        WindowSizeState::Fullscreen => "fullscreen",
    }
}

/// The fields of one [`WINDOW_SIZED`] record, spelled once for the session
/// that writes it and every consumer that reads the line back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SizedRecord<'a> {
    /// The served window, by its window-channel id.
    pub window: u64,
    /// The size state, as [`size_state_name`] spells it.
    pub state: &'a str,
    /// The client extent the state gave, in pixels.
    pub extent: (u32, u32),
    /// How the frame carrying it reached the display.
    pub path: &'a str,
}

impl<'a> SizedRecord<'a> {
    const WINDOW: &'static str = "window";
    const STATE: &'static str = "state";
    const WIDTH: &'static str = "width";
    const HEIGHT: &'static str = "height";
    const PATH: &'static str = "path";

    /// The record as the fields it is logged with.
    #[must_use]
    pub fn fields(&self) -> [Field<'a>; 5] {
        [
            Field {
                key: Self::WINDOW,
                value: FieldValue::UnsignedInt(self.window),
            },
            Field {
                key: Self::STATE,
                value: FieldValue::Str(self.state),
            },
            Field {
                key: Self::WIDTH,
                value: FieldValue::UnsignedInt(u64::from(self.extent.0)),
            },
            Field {
                key: Self::HEIGHT,
                value: FieldValue::UnsignedInt(u64::from(self.extent.1)),
            },
            Field {
                key: Self::PATH,
                value: FieldValue::Str(self.path),
            },
        ]
    }

    /// Read a record back through `field`, which answers the rendered value
    /// the line carries under a key; `None` if any field is absent or an
    /// integer does not parse.
    pub fn read(field: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        Some(Self {
            window: field(Self::WINDOW)?.parse().ok()?,
            state: field(Self::STATE)?,
            extent: (
                field(Self::WIDTH)?.parse().ok()?,
                field(Self::HEIGHT)?.parse().ok()?,
            ),
            path: field(Self::PATH)?,
        })
    }
}

/// Event id of the one-shot announcement that an open menu chain's plates
/// reached the display, in the desktop session's reserved range.
///
/// The sibling of [`WINDOW_SHOWN`], for the surfaces no application owns. A
/// chain's plates are the session's own compositor windows, so nothing on the
/// window channel says a word about them: an application learns that its open
/// was *accepted* and never that a plate was drawn, and the desktop's own menus
/// cross no channel at all. So "the menu is on screen" is announced here or
/// nowhere — which is what lets a user diagnosing a menu that never appeared,
/// or a QEMU vertical deciding when a plate is worth reading and clicking,
/// gate on a fact instead of a delay.
pub const MENU_SHOWN: EventId = EventId(20_006);

/// The exact message [`MENU_SHOWN`] is emitted with. A log consumer matches on
/// this constant rather than on a copy of its text.
pub const MENU_SHOWN_MESSAGE: &str = "menu chain on screen";

/// Event id of the record the session emits when it hands a window's frame
/// region back under memory pressure, in the desktop session's reserved
/// range.
///
/// Every other reclaim decision on the machine is recorded — a cache's
/// evictions and refusals through `lib/reclaim`'s audit sink, the band itself
/// by the kernel — and window content is the largest block the desktop gives
/// back, so leaving it silent would make the one release that matters most the
/// only one nobody can see. It is also the only reclaim the *user* can
/// perceive, since the owning application is asked to re-establish its pixels
/// afterwards.
pub const CONTENT_RELEASED: EventId = EventId(20_005);

/// The exact message [`CONTENT_RELEASED`] is emitted with. A log consumer
/// matches on this constant rather than on a copy of its text.
pub const CONTENT_RELEASED_MESSAGE: &str = "window content released under memory pressure";

/// The freshly opened popup's fill until its app's first present lands: an
/// opaque near-black, so a plate whose content lands a frame later is never
/// stale or transparent pixels.
///
/// A popup is placed relative to its parent's client and shown at once
/// because the gesture that opened it is the user's own; a *top-level* served
/// window has no such fill, because it is not shown until its application has
/// presented something to see.
const OPEN_FILL: Color = Color::rgb(0x20, 0x20, 0x24);

/// Top-left of the first opened window, in screen pixels. Public so a
/// host-side observer (the AW3 QEMU vertical's screendump assertion)
/// measures the served window where the session actually places it,
/// never a re-derived guess.
pub const CASCADE_ORIGIN: i32 = 48;

/// Cascade step between successively opened windows, in screen pixels.
const CASCADE_STEP: i32 = 32;

/// Number of cascade steps before the placement wraps back to
/// [`CASCADE_ORIGIN`], so late windows never walk off screen.
const CASCADE_WRAP: i32 = 8;

/// How far a served window has got towards being visible, so the
/// [`WINDOW_SHOWN`] announcement is made only for a window whose pixels
/// genuinely reached the screen — once, and once again after a release took
/// them away.
#[derive(Clone, Copy, Eq, PartialEq)]
enum FirstFrame {
    /// Opened, and never presented into: the window is still off screen,
    /// because there is nothing of the application's to show.
    ///
    /// Distinct from [`Awaited`](Self::Awaited), which is a window already on
    /// screen whose pixels memory pressure took back: that one is minimised or
    /// not by the user's own choice, and a present must not un-minimise it.
    Unpresented,
    /// Mapped, but holding no pixels of the application's: a popup before its
    /// first present, or a window whose pixels memory pressure took back.
    Awaited,
    /// A present landed, so the next frame the display takes carries it.
    Painted,
    /// A frame carrying it reached the display, and that was announced.
    Shown,
}

/// One served window's session-side state.
struct WindowRecord {
    /// The compositor window presenting this served window, which reads the
    /// client's frames where they lie (`Compositor::show_client_frame`).
    wm: WindowId,
    /// What the window is to the window it may hang from. It is what tells
    /// a close which teardown the surface takes and a move whom to report
    /// it to; the window manager holds the same link itself for stacking, so
    /// no re-assertion happens here.
    standing: Standing,
    /// How far this window has got towards being seen.
    first_frame: FirstFrame,
    /// Whether a retitle of this already-shown window has yet to be carried
    /// by a frame that reached the display.
    retitled: bool,
    /// A size state applied to this window and not yet on screen: the state
    /// and the client extent it was given.
    sized: Option<(WindowSizeState, (u32, u32))>,
    /// The extent of the frame the application last presented.
    presented_extent: Option<(u32, u32)>,
    /// The process the kernel attested opened this window (a popup inherits
    /// its parent's). What a menu chain's information row resolves its
    /// attested identity from.
    owner: ProcId,
    /// When a press first reaches the window.
    armed: Armed,
    /// Whether, as it was last told, it is on show.
    on_show: bool,
    /// The serial of the present the desktop frame being composed carries.
    latched: Option<u64>,
    /// The serial of the present the desktop frame queued on the display
    /// carries, and whether the window's pixels are in that frame, until the
    /// display reports it on screen.
    queued: Option<(u64, bool)>,
    /// The newest serial whose fate the window was told: fates go in serial
    /// order, so none names a present older than one already finished.
    told: u64,
    /// Where a top-level window's client area stood when its owner last
    /// moved it or was told of a move: how far it is from there now is how
    /// far the user or the window manager moved it.
    origin: Option<Point>,
    /// How many of its owner's top-level windows stood in front of it when
    /// its owner was last told.
    stacked: Option<u32>,
    /// The stack generation at which it was last told it was put somewhere.
    restacked: u64,
}

impl WindowRecord {
    /// Whether a frame reaching the display may owe this window an
    /// announcement: its first painted frame, a retitle, or a size state.
    fn announces(&self) -> bool {
        self.first_frame == FirstFrame::Painted
            || (self.first_frame == FirstFrame::Shown && self.retitled)
            || self.sized.is_some()
    }
}

/// A top-level window's place among its owner's top-level windows, as one walk
/// of the stack found it.
#[derive(Clone, Copy, Debug)]
struct OwnPlace {
    window_id: u64,
    owner: ProcId,
    /// How many windows of any owner's the walk passed before this one.
    front: u32,
    /// How many of its owner's top-level windows stand in front of it.
    depth: u32,
    /// The stack generation at which its family was last put somewhere.
    restacked: u64,
}

/// When a served window first answers a press: a dialog only a moment after
/// its content is first shown, so a press meant for what was there before it
/// cannot answer it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Armed {
    /// From the start: any window but a dialog.
    Always,
    /// A dialog whose content has not been shown yet.
    Unseen,
    /// A dialog shown, from this instant.
    From(u64),
}

/// What a served window is to the window it may hang from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Standing {
    /// A window of its own, listed on the taskbar.
    TopLevel,
    /// An undecorated popup the compositor window holds and its application
    /// places.
    Popup(WindowId),
    /// A tool window the compositor window holds, framed and moved by the
    /// user, its moves reported to its owner.
    Tool(WindowId),
    /// A dialog window the compositor window owns, placed over it by the
    /// session and holding it when owner-modal.
    Dialog(WindowId),
    /// A window kept at its offset from the compositor window it is attached
    /// to, which its application places.
    Attached(WindowId),
    /// A window attached to the desktop, behind every other: where its
    /// application has it on the work area, and where it goes with the next
    /// frame it presents.
    OnDesktop { at: Point, next: Point },
    /// A desktop layer surface, placed by depth rather than among its
    /// owner's windows.
    Layer,
}

impl Standing {
    /// The compositor window a transient hangs from; `None` for a window of
    /// its own.
    const fn parent(self) -> Option<WindowId> {
        match self {
            Self::TopLevel | Self::Layer | Self::OnDesktop { .. } => None,
            Self::Popup(parent)
            | Self::Tool(parent)
            | Self::Dialog(parent)
            | Self::Attached(parent) => Some(parent),
        }
    }
}

/// The session's bookkeeping for every live served window.
#[derive(Default)]
pub struct SessionWindows {
    /// Window-channel id → session-side record.
    records: BTreeMap<u64, WindowRecord>,
    /// Compositor id → window-channel id, for routing input back to the
    /// owning app.
    by_wm: BTreeMap<WindowId, u64>,
    /// Monotonic count of opens, driving the cascade placement.
    opened: u64,
    /// Windows opened since the last drain, each with the kernel-attested
    /// process that opened it, awaiting identification of the application
    /// they belong to.
    opened_owners: Vec<(WindowId, ProcId)>,
    /// Window-channel ids that successfully presented content since the
    /// last frame-report decision. Drained with the report so a frame whose
    /// only content is the Switchboard's own paint is not reported back.
    presented: Vec<u64>,
    /// App-ward events the host produced while answering a request and
    /// the serve loop has yet to deliver.
    ///
    /// A host holds no event sink, and a size-state change still owes its
    /// app the new extent — on the one `Resized` path every other extent
    /// change takes, so the hold-back and the client's folding treat it
    /// identically.
    owed: VecDeque<WindowEvent>,
    /// Each top-level window's place among its owner's as the stack last
    /// stood, kept between walks so none allocates.
    places: Vec<OwnPlace>,
    /// The stack generation the last walk saw.
    stack_seen: u64,
    /// The top-level window whose owner is to be told once the user no
    /// longer has hold of it.
    grab_told: Option<u64>,
    /// Window-channel ids closed since the last take, whose previews the serve
    /// loop has yet to withdraw: a teardown bridge cannot reach the preview
    /// desk, and every close reaches this table.
    closed: Vec<u64>,
    /// Presents set aside unshown since the last take, by window and serial,
    /// whose fates the serve loop has yet to time: a bridge reads no clock.
    unseen: Vec<(u64, u64)>,
    /// Applications whose icon-bar slot went since the last take, whose
    /// question the serve loop has yet to take down: a teardown bridge cannot
    /// reach the prompt, and every exit of an application holding a slot
    /// reaches this table.
    withdrawn: Vec<ProcId>,
    /// The steps drops onto the desktop took since the last take, by the
    /// window their drag began in and the drop's report: each a source's, or
    /// the end a window's going made. A host cannot reach the desktop, and
    /// every step reaches this table.
    landings: Vec<(u64, u32, LandingStep)>,
    /// The seat's desktop layer surface and its two feeds.
    pub layers: LayerState,
    /// The served window the seat last carried a key or a button press to:
    /// the one the user is working in, which a window that only took the
    /// keyboard by opening is not.
    worked_in: Option<u64>,
    /// The alerts applications have up.
    pub alerts: Alerts,
    /// The desktop's window for joining a Wi-Fi network, while it is up.
    pub wifi_join: crate::wifijoin::JoinWindows,
    /// Which windows are held modal, and by what: an alert, an owner-modal
    /// dialog, or a pick.
    pub holds: Holds,
    /// The hold each pick took on the window that asked for it, while it is
    /// up.
    pick_holds: BTreeMap<PickId, Hold>,
    /// Whether nobody could see the desktop, and the compositor's
    /// [`shown_generation`](Compositor::shown_generation), when the served
    /// windows were last told which of them are on show; `None` once another is
    /// served.
    desktop_covered: bool,
    shown_seen: Option<u64>,
    /// The display present the queued serials wait on: its configuration's
    /// event port and the present's number.
    awaiting: Option<(u64, u64)>,
    /// Whether a record may hold a latched serial, so a frame carrying none
    /// walks no window.
    latched_any: bool,
}

/// How the display took a desktop frame ([`SessionWindows::frame_handed`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameOutcome {
    /// On screen when the present returned, at `at_ns`.
    Shown {
        /// When, on the monotonic clock.
        at_ns: u64,
    },
    /// Queued as present `seq` of the display configuration whose events
    /// arrive at `port`, to be on screen at its latch.
    Queued {
        /// The configuration's event port.
        port: u64,
        /// The present's number within it.
        seq: u64,
    },
    /// The frame changed nothing on the screen of the configuration whose
    /// events arrive at `port`, so what was latched is on it as it stands, or
    /// as the present it has queued stands.
    Unchanged {
        /// The configuration's event port.
        port: u64,
    },
    /// The display could not take the frame yet, so what was latched goes
    /// with a later one.
    Deferred,
    /// Nothing can reach the display.
    Unsent,
}

impl FrameOutcome {
    /// How `ring`, the one a frame can reach if any, took the desktop frame
    /// just handed to it, given what it held on screen and queued `before`:
    /// shown, queued for its latch, put off while the compositor still owes
    /// it `damaged` work, changing nothing on screen, or with nowhere to go.
    #[must_use]
    pub fn of(
        ring: Option<&impl FrameRing>,
        before: Option<(Option<OnScreen>, Option<u64>)>,
        damaged: bool,
    ) -> Self {
        let Some(ring) = ring else {
            return Self::Unsent;
        };
        let (shown, queued) = before.unwrap_or_default();
        match (ring.on_screen(), ring.queued()) {
            (Some(now), _) if Some(now) != shown => Self::Shown { at_ns: now.at_ns },
            (_, Some(seq)) if Some(seq) != queued => Self::Queued {
                port: ring.events_port(),
                seq,
            },
            _ if damaged => Self::Deferred,
            _ => Self::Unchanged {
                port: ring.events_port(),
            },
        }
    }
}

/// The reports that move apps told the keyboard rests on `told` to where it
/// rests `now`: the window that lost it learns first, then the one that gained
/// it, and nothing when it has not moved.
pub fn focus_reports(told: Option<u64>, now: Option<u64>) -> impl Iterator<Item = WindowEvent> {
    let moved = told != now;
    let report = move |window: Option<u64>, focused: bool| {
        window
            .filter(|_| moved)
            .map(|window_id| WindowEvent::Focus { window_id, focused })
    };
    report(told, false).into_iter().chain(report(now, true))
}

impl SessionWindows {
    /// An empty window table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The window `by` of pick `pick` holds compositor window `held`, which
    /// asked for it, until the pick concludes.
    pub fn hold_for_pick(&mut self, pick: PickId, held: WindowId, by: WindowId) {
        if let Some(earlier) = self.pick_holds.insert(pick, Hold { held, by }) {
            let _ = self.holds.release(earlier.by);
        }
        self.holds.take(held, by);
    }

    /// Pick `pick` concluded: release the hold its picker took, answering what
    /// takes the keyboard — the front of the window it held, where the picker
    /// handed the keyboard back to that window and something else still holds
    /// it — given that `focused` has it now.
    ///
    /// The keyboard stays wherever the user took it while the pick was up.
    pub fn release_pick_hold(
        &mut self,
        pick: PickId,
        focused: Option<WindowId>,
    ) -> Option<WindowId> {
        let hold = self.pick_holds.remove(&pick)?;
        let front = self.holds.release(hold.by)?;
        (focused == Some(hold.held) && front != hold.held).then_some(front)
    }

    /// The window-channel id of the served window shown as `wm`, if any
    /// (the taskbar and popup windows are not served windows).
    #[must_use]
    pub fn ipc_id(&self, wm: WindowId) -> Option<u64> {
        self.by_wm.get(&wm).copied()
    }

    /// What the owner of the window shown as `window` is told its pointer did
    /// at `local` in its client: for the press a guest's drag is carried from,
    /// by the drag's places, `own` saying what of what lies under the pointer
    /// is the owner's. None for a window no application is served.
    #[must_use]
    pub fn pointer_event(
        &self,
        (shell, compositor, strip): (&DesktopShell, &Compositor, &[AppGroup]),
        (window, local): (WindowId, Point),
        (action, at_ns): (PointerAction, u64),
        own: impl FnOnce(u64, UnderDrag) -> HostedDragOver,
    ) -> Option<WindowEvent> {
        let window_id = self.ipc_id(window)?;
        let modifiers = modifiers_to_abi(shell.modifiers());
        if let Some(at) = shell.guest_drag_spot(window) {
            return Some(WindowEvent::HostedDrag {
                window_id,
                at,
                over: own(window_id, self.under_pointer(shell, compositor, strip)),
                action,
                modifiers,
            });
        }
        Some(WindowEvent::Pointer {
            window_id,
            x: u32::try_from(local.x).ok()?,
            y: u32::try_from(local.y).ok()?,
            action,
            modifiers,
            at_ns,
        })
    }

    /// What of an application's the pointer is over: the client of a window
    /// nothing holds, or a guest's slot on the bar.
    fn under_pointer(
        &self,
        shell: &DesktopShell,
        compositor: &Compositor,
        strip: &[AppGroup],
    ) -> UnderDrag {
        let at = shell.router().pointer();
        let Some(over) = compositor.window_at(at) else {
            return UnderDrag::Nothing;
        };
        if let Some(window_id) = self.ipc_id(over) {
            let inside = compositor
                .window_client_rect(over)
                .is_some_and(|client| client.contains(at));
            return if inside && !self.is_held(window_id) {
                UnderDrag::Window(window_id)
            } else {
                UnderDrag::Nothing
            };
        }
        let taskbar = shell.session().taskbar();
        taskbar
            .app_slot_at(at, compositor.scale())
            .and_then(|index| strip.get(index))
            .and_then(|group| Some(UnderDrag::Slot(group.owner, group.hosted?)))
            .unwrap_or(UnderDrag::Nothing)
    }

    /// Note an app-ward event the seat delivered: a key or a button press is
    /// the user working in its window. A release or a modifier change is not:
    /// a window that took the keyboard by opening receives the release of a
    /// key pressed before it existed.
    pub fn note_delivered(&mut self, event: &WindowEvent) {
        let pressed = match event {
            WindowEvent::Key { key, .. } => matches!(key, KeyInput::Pressed { .. }),
            WindowEvent::Pointer { action, .. } | WindowEvent::HostedDrag { action, .. } => {
                matches!(action, PointerAction::Pressed(_))
            }
            _ => false,
        };
        if pressed {
            self.worked_in = event.window_id();
        }
    }

    /// Note the user's press on the served window `ipc`'s close control: a
    /// request to that window's application, so the user working in it as a
    /// press inside it would be.
    fn note_close_pressed(&mut self, ipc: u64) {
        self.worked_in = Some(ipc);
    }

    /// Whether the served window `ipc` is the one the user last pressed a key
    /// or a button in.
    #[must_use]
    pub fn worked_in(&self, ipc: u64) -> bool {
        self.worked_in == Some(ipc)
    }

    /// The served window holding `shell`'s keyboard, as its channel id.
    #[must_use]
    pub fn focused(&self, shell: &DesktopShell) -> Option<u64> {
        shell.router().focused().and_then(|wm| self.ipc_id(wm))
    }

    /// The compositor window showing the served window `ipc`, if it is live.
    #[must_use]
    pub fn wm_id(&self, ipc: u64) -> Option<WindowId> {
        self.records.get(&ipc).map(|record| record.wm)
    }

    /// Whether the served window `ipc` is held modal.
    #[must_use]
    pub fn is_held(&self, ipc: u64) -> bool {
        self.wm_id(ipc)
            .is_some_and(|wm| self.holder_of(wm).is_some())
    }

    /// What holds compositor window `wm` modal, if anything: its own holder,
    /// or the holder of the window a popup or tool window of it belongs to,
    /// since both act on their owner's content, or of the window an attached
    /// one is part of.
    #[must_use]
    pub fn holder_of(&self, wm: WindowId) -> Option<WindowId> {
        self.holds.holder(wm).or_else(|| {
            let record = self.by_wm.get(&wm).and_then(|ipc| self.records.get(ipc))?;
            match record.standing {
                Standing::Popup(owner) | Standing::Tool(owner) => self.holds.holder(owner),
                Standing::Attached(parent) => self.holder_of(parent),
                Standing::TopLevel
                | Standing::Dialog(_)
                | Standing::Layer
                | Standing::OnDesktop { .. } => None,
            }
        })
    }

    /// Whether `event` may reach the served window it names: nothing that
    /// starts input reaches a held window, and no press reaches a dialog
    /// before it has been seen a moment. `now` is read only to decide that.
    pub fn admits(&self, event: &WindowEvent, now: impl FnOnce() -> u64) -> bool {
        let Some(record) = event.window_id().and_then(|id| self.records.get(&id)) else {
            return true;
        };
        if !reaches_held_window(event) && self.holder_of(record.wm).is_some() {
            return false;
        }
        match record.armed {
            Armed::Always => true,
            Armed::Unseen => !is_press(event),
            Armed::From(at) => !is_press(event) || now() >= at,
        }
    }

    /// Start the arm delay of every dialog whose content the frame about to be
    /// shown carries for the first time.
    pub fn stamp_dialogs(&mut self, now_ns: u64) {
        for record in self.records.values_mut() {
            if record.armed == Armed::Unseen
                && matches!(record.first_frame, FirstFrame::Painted | FirstFrame::Shown)
            {
                record.armed = Armed::From(now_ns.saturating_add(ALERT_ARM_NS));
            }
        }
    }

    /// Note that the served window `ipc` was given `state` at a client of
    /// `extent`, to be announced once a frame drawn at that extent is on the
    /// display ([`report_on_screen`](Self::report_on_screen)).
    ///
    /// Every path that applies a size state records it here, so a state the
    /// user chose from the title bar is announced exactly as one the
    /// application asked for.
    fn note_sized(&mut self, ipc: u64, state: WindowSizeState, extent: (u32, u32)) {
        if let Some(record) = self.records.get_mut(&ipc) {
            record.sized = Some((state, extent));
        }
    }

    /// Fit every window to a screen that changed size, owing each application
    /// whose window changed size its new extent.
    pub fn refit(&mut self, compositor: &mut Compositor, work_area: Rect) {
        let resized = compositor.refit_windows(work_area);
        self.owe_resized(resized);
        self.replace_on_desktop(compositor, work_area);
    }

    /// Every window attached to the desktop put back at its place on
    /// `work_area`, which is its application's to choose however the screen
    /// changes.
    fn replace_on_desktop(&self, compositor: &mut Compositor, work_area: Rect) {
        for record in self.records.values() {
            if let Standing::OnDesktop { at, .. } = record.standing {
                compositor.move_window(record.wm, on_work_area(work_area, at));
            }
        }
    }

    /// Put back where `before` says every window a change of size moved and
    /// nothing has moved since — each still where `after` left it — owing
    /// each application whose window changed size its new extent.
    pub fn restore_placements(
        &mut self,
        compositor: &mut Compositor,
        (before, after): (&[Placement], &[Placement]),
        work_area: Rect,
    ) {
        let resized = compositor.restore_placements(before, after, work_area);
        self.owe_resized(resized);
        self.replace_on_desktop(compositor, work_area);
    }

    /// Note top-level window `window_id` where its owner, who asked for its
    /// client at `wanted`, just had it put: the move is told its owner only
    /// as far as the window is from there.
    fn moved_by_owner(&mut self, window_id: u64, wanted: Point, compositor: &Compositor) {
        let Some(record) = self.records.get_mut(&window_id) else {
            return;
        };
        let stands = compositor
            .window_client_rect(record.wm)
            .map(|client| client.origin);
        record.origin = stands;
        if let Some(stands) = stands.filter(|&stands| stands != wanted) {
            self.owed.push_back(WindowEvent::Moved {
                window_id,
                dx: stands.x.saturating_sub(wanted.x),
                dy: stands.y.saturating_sub(wanted.y),
                held: false,
            });
        }
    }

    /// Whether `window_id` has yet to be shown: nothing its owner presented
    /// has come.
    fn is_unpresented(&self, window_id: u64) -> bool {
        self.records
            .get(&window_id)
            .is_some_and(|record| record.first_frame == FirstFrame::Unpresented)
    }

    /// The served top-level window `wm` is: never a layer surface, which is
    /// placed by depth rather than among its owner's windows.
    fn placed_window(&self, wm: WindowId) -> Option<(u64, &WindowRecord)> {
        let &window_id = self.by_wm.get(&wm)?;
        let record = self.records.get(&window_id)?;
        (record.standing == Standing::TopLevel).then_some((window_id, record))
    }

    /// Each top-level window's place among its owner's into `places`, front
    /// to back.
    fn find_places(&mut self, compositor: &Compositor) {
        self.places.clear();
        let mut front = 0u32;
        for (wm, restacked) in compositor.stacking().rev() {
            let Some((window_id, record)) = self.placed_window(wm) else {
                continue;
            };
            self.places.push(OwnPlace {
                window_id,
                owner: record.owner,
                front,
                depth: 0,
                restacked,
            });
            front = front.saturating_add(1);
        }
        // In place, so no walk allocates: each owner's windows are numbered
        // together in front-to-back order, then put back in it.
        self.places
            .sort_unstable_by_key(|place| (place.owner, place.front));
        let mut previous = None;
        let mut depth = 0u32;
        for place in &mut self.places {
            depth = if previous == Some(place.owner) {
                depth.saturating_add(1)
            } else {
                0
            };
            previous = Some(place.owner);
            place.depth = depth;
        }
        self.places.sort_unstable_by_key(|place| place.front);
    }

    /// Owe each owner every top-level window of its own put somewhere in the
    /// stack, or that its other windows moved around, since it was last told:
    /// so the latest report of each says where it stands among them.
    pub fn owe_restacks(&mut self, compositor: &Compositor) {
        let generation = compositor.stack_generation();
        if generation == self.stack_seen {
            return;
        }
        self.stack_seen = generation;
        self.find_places(compositor);
        for place in &self.places {
            let Some(record) = self.records.get_mut(&place.window_id) else {
                continue;
            };
            let moved = record.restacked != place.restacked;
            if record.stacked == Some(place.depth) && !moved {
                continue;
            }
            record.stacked = Some(place.depth);
            record.restacked = place.restacked;
            self.owed.push_back(WindowEvent::Restacked {
                window_id: place.window_id,
                depth: place.depth,
                moved,
            });
        }
    }

    /// What the user asked of window `wm`'s scroll bar along `axis`, as the
    /// event its owner is told, when `wm` is a served window.
    ///
    /// Delivered as it happens rather than owed to the end of the wake, so a
    /// click that followed the scroll in the same batch reaches the owner
    /// after it.
    #[must_use]
    pub fn scroll_event(
        &self,
        wm: WindowId,
        axis: ScrollAxis,
        request: ScrollRequest,
    ) -> Option<WindowEvent> {
        Some(WindowEvent::ScrollRequested {
            window_id: self.ipc_id(wm)?,
            axis,
            request,
        })
    }

    /// Owe each top-level window's owner how far the user or the window
    /// manager moved it since it was last told or moved it itself, never
    /// where it is; and the owner of the one last told to be in the user's
    /// hold that they let go, `grabbed` being the window they now have hold
    /// of.
    pub fn owe_moves(&mut self, compositor: &mut Compositor, grabbed: Option<WindowId>) {
        let mut told = self.grab_told.take();
        for (wm, now) in compositor.take_client_moves() {
            let Some(window_id) = self.placed_window(wm).map(|(window_id, _)| window_id) else {
                continue;
            };
            let Some(record) = self.records.get_mut(&window_id) else {
                continue;
            };
            if let Some(was) = record.origin.replace(now).filter(|&was| was != now) {
                let held = grabbed == Some(wm);
                if held {
                    self.grab_told = Some(window_id);
                } else if told == Some(window_id) {
                    told = None;
                }
                self.owed.push_back(WindowEvent::Moved {
                    window_id,
                    dx: now.x.saturating_sub(was.x),
                    dy: now.y.saturating_sub(was.y),
                    held,
                });
            }
        }
        let Some((window_id, record)) = told.and_then(|id| Some((id, self.records.get(&id)?)))
        else {
            return;
        };
        if grabbed == Some(record.wm) {
            self.grab_told = told;
        } else {
            self.owed.push_back(WindowEvent::Moved {
                window_id,
                dx: 0,
                dy: 0,
                held: false,
            });
        }
    }

    /// Owe each owner whose window's client the window manager resized when
    /// the window's frame re-banded the extent it now has.
    pub fn owe_rebanded(&mut self, compositor: &mut Compositor) {
        self.owe_resized(compositor.take_rebanded());
    }

    fn owe_resized(
        &mut self,
        resized: impl IntoIterator<Item = (WindowId, WindowSizeState, Rect)>,
    ) {
        for (wm, state, client) in resized {
            let Some(window_id) = self.ipc_id(wm) else {
                continue;
            };
            self.note_sized(window_id, state, (client.width, client.height));
            self.owed.push_back(WindowEvent::Resized {
                window_id,
                width_px: client.width,
                height_px: client.height,
                state,
            });
        }
    }

    /// Window-channel ids that successfully presented since the last take,
    /// clearing the set so the next report decision starts fresh.
    pub fn take_presented(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.presented)
    }

    /// Hand `deliver` each app-ward event owed when called, oldest first,
    /// with the windows, so each is delivered once; what delivering one owes
    /// waits for the next call.
    pub fn deliver_owed(&mut self, mut deliver: impl FnMut(&mut Self, WindowEvent)) {
        for _ in 0..self.owed.len() {
            let Some(event) = self.owed.pop_front() else {
                return;
            };
            deliver(self, event);
        }
    }

    /// The app-ward events owed, taken so each is seen once.
    #[cfg(test)]
    pub fn take_owed_events(&mut self) -> Vec<WindowEvent> {
        self.owed.drain(..).collect()
    }

    /// The window-channel ids closed since the last take, clearing the list so
    /// each close is answered once.
    pub fn take_closed(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.closed)
    }

    /// The applications whose icon-bar slot went since the last take,
    /// clearing the list so each is answered once.
    pub fn take_withdrawn(&mut self) -> Vec<ProcId> {
        core::mem::take(&mut self.withdrawn)
    }

    /// The steps drops onto the desktop took since the last take, in the
    /// order taken, clearing the list so each is answered once.
    pub fn take_landings(&mut self) -> Vec<(u64, u32, LandingStep)> {
        core::mem::take(&mut self.landings)
    }

    /// End the drop numbered `serial` window `window_id`'s drag concluded on
    /// the desktop, as its source would: a later drop of the window's
    /// displaced it.
    pub fn end_landing(&mut self, window_id: u64, serial: u32) {
        self.landings.push((window_id, serial, LandingStep::Ended));
    }

    /// Report what the frame just handed to the display shows of the served
    /// windows: each whose awaited frame it carries, each already on screen
    /// whose new title it carries, and each whose last applied size state it
    /// carries at that state's extent, where `visible` says the window was
    /// composited into it.
    ///
    /// Nothing is reported for a frame the desktop's own drawing has not
    /// `settled` in — text still drawn without its glyphs, a shadow part-way
    /// between its levels — because a reader of the screen at the witness
    /// would see a transition rather than the window as it stays. What is
    /// held is reported with the first settled frame, which always follows:
    /// the glyphs landing and the shadow's last step each repaint.
    ///
    /// Called immediately after a frame was handed to the display, which is
    /// what makes the claims true: a window the application has presented into
    /// is carried by that frame, so it is on screen now. A window still
    /// awaiting its first present says nothing — its body is the session's own
    /// opening fill, not the application's pixels — and one already announced
    /// is not announced again until [`content_released`](Self::content_released)
    /// makes it awaited afresh. A first frame carries the title the window
    /// wears, so it retires any retitle still pending; a retitle is announced
    /// only for a window whose own pixels are on screen, so the record never
    /// claims a title bar over a released or hidden window, and a burst of
    /// retitles between two frames is one announcement. A size state is
    /// announced only once the application has presented at the extent the
    /// state gave it, so the record never claims a window is fullscreen while
    /// the display still shows the frame it drew before; a burst of changes
    /// between two frames is one announcement, of the last.
    ///
    /// Taking reporters rather than returning collections, so an ordinary
    /// frame allocates nothing; `settled` and `visible`, which take locks and
    /// search the compositor's windows, are asked only once an announcement is
    /// pending.
    pub fn report_on_screen(
        &mut self,
        settled: impl FnOnce() -> bool,
        visible: impl Fn(WindowId) -> bool,
        mut shown: impl FnMut(u64),
        mut retitled: impl FnMut(u64),
        mut sized: impl FnMut(u64, WindowSizeState, (u32, u32)),
    ) {
        if !self.records.values().any(WindowRecord::announces) || !settled() {
            return;
        }
        for (&ipc, record) in &mut self.records {
            match record.first_frame {
                FirstFrame::Painted => {
                    record.first_frame = FirstFrame::Shown;
                    record.retitled = false;
                    shown(ipc);
                }
                FirstFrame::Shown if record.retitled && visible(record.wm) => {
                    record.retitled = false;
                    retitled(ipc);
                }
                _ => {}
            }
            let Some((state, extent)) = record.sized else {
                continue;
            };
            if record.first_frame == FirstFrame::Shown
                && record.presented_extent == Some(extent)
                && visible(record.wm)
            {
                record.sized = None;
                sized(ipc, state, extent);
            }
        }
    }

    /// Window `ipc`'s present `serial` is what the desktop frame being
    /// composed shows of it. A window the session serves no application for
    /// is told nothing.
    pub fn frame_latched(&mut self, ipc: u64, serial: u64) {
        if let Some(record) = self.records.get_mut(&ipc) {
            record.latched = Some(serial);
            self.latched_any = true;
        }
    }

    /// The desktop frame carrying every latched present went to the display at
    /// `now_ns`, which answered `outcome`. A present it showed and one whose
    /// frame can reach no display are finished now, one queued waits for the
    /// latch, and one deferred goes with a later frame. One that changed
    /// nothing on screen is finished now, or with the present queued before it
    /// on the same configuration. `on_display` says whether a window's pixels
    /// are in the frame just handed.
    ///
    /// Presents waiting on another configuration's latch, or on a display no
    /// frame can reach, are finished unseen: one present is in flight at a
    /// time, so the display that replaced theirs will never report it.
    pub fn frame_handed(
        &mut self,
        outcome: FrameOutcome,
        now_ns: u64,
        on_display: impl Fn(WindowId) -> bool,
    ) {
        match outcome {
            FrameOutcome::Shown { at_ns } => {
                self.drop_awaited(now_ns);
                self.finish_latched(at_ns, on_display);
            }
            FrameOutcome::Queued { port, seq } => {
                self.drop_awaited(now_ns);
                self.queue_latched((port, seq), on_display);
            }
            FrameOutcome::Unchanged { port } => match self.awaiting {
                Some(awaited) if awaited.0 == port => self.queue_latched(awaited, on_display),
                _ => {
                    self.drop_awaited(now_ns);
                    self.finish_latched(now_ns, on_display);
                }
            },
            FrameOutcome::Deferred => {}
            FrameOutcome::Unsent => {
                self.drop_awaited(now_ns);
                self.finish_latched(now_ns, |_| false);
            }
        }
    }

    /// Finish unseen, at `now_ns`, every present waiting on a latch that will
    /// never be reported.
    fn drop_awaited(&mut self, now_ns: u64) {
        if self.awaiting.take().is_some() {
            let unseen =
                |record: &mut WindowRecord| record.queued.take().map(|(serial, _)| (serial, false));
            self.finish(unseen, now_ns);
        }
    }

    /// Finish every latched present at `at_ns`, shown where `shown` says the
    /// window's pixels are in the frame.
    fn finish_latched(&mut self, at_ns: u64, shown: impl Fn(WindowId) -> bool) {
        if core::mem::take(&mut self.latched_any) {
            let latched = |record: &mut WindowRecord| {
                let wm = record.wm;
                record.latched.take().map(|serial| (serial, shown(wm)))
            };
            self.finish(latched, at_ns);
        }
    }

    /// Every latched present waits for `awaited`, the display present carrying
    /// it — its configuration's event port and the present's number — shown
    /// where `shown` says the window's pixels are in that frame.
    fn queue_latched(&mut self, awaited: (u64, u64), shown: impl Fn(WindowId) -> bool) {
        if !core::mem::take(&mut self.latched_any) {
            return;
        }
        let mut any = false;
        for record in self.records.values_mut() {
            if let Some(serial) = record.latched.take() {
                record.queued = Some((serial, shown(record.wm)));
                any = true;
            }
        }
        if any {
            self.awaiting = Some(awaited);
        }
    }

    /// Take `ring`'s latches, finishing the presents the newest put on
    /// screen. Answers whether a present that waited on one may now go.
    ///
    /// Every path that drains a ring drains it here, since a latch taken and
    /// not reported leaves its presents to be finished unseen.
    pub fn take_latches(&mut self, ring: &mut impl FrameRing) -> bool {
        let released = ring.take_events();
        if let Some(latch) = ring.on_screen() {
            self.frame_on_screen(ring.events_port(), latch);
        }
        released
    }

    /// The display configuration whose events arrive at `port` reports
    /// `latch` on screen: the presents its queued frame carried are finished
    /// at the latch's moment, if that frame is the one or one before it,
    /// shown as that frame shows each window.
    fn frame_on_screen(&mut self, port: u64, latch: OnScreen) {
        if self
            .awaiting
            .is_some_and(|(awaited, seq)| awaited == port && latch.seq >= seq)
        {
            self.awaiting = None;
            self.finish(|record| record.queued.take(), latch.at_ns);
        }
    }

    /// Window `ipc`'s presents up to `serial` were set aside unshown — their
    /// frames dropped by a resize or a release, or refused — their fates owed
    /// once [`Self::time_unseen`] times them.
    pub fn frames_unseen(&mut self, ipc: u64, serial: u64) {
        if self.records.contains_key(&ipc) {
            self.unseen.push((ipc, serial));
        }
    }

    /// Owe every present set aside since the last call its fate, unseen at
    /// `now_ns`, for a window still open.
    pub fn time_unseen(&mut self, now_ns: u64) {
        let Self {
            unseen,
            records,
            owed,
            ..
        } = self;
        for (window_id, serial) in unseen.drain(..) {
            if let Some(record) = records.get_mut(&window_id) {
                Self::tell(owed, window_id, record, (serial, now_ns, false));
            }
        }
    }

    /// Owe every window whose record `take` yields a present its fate, at
    /// `at_ns`: the serial, and whether the window's pixels are on screen.
    fn finish(
        &mut self,
        mut take: impl FnMut(&mut WindowRecord) -> Option<(u64, bool)>,
        at_ns: u64,
    ) {
        for (&window_id, record) in &mut self.records {
            if let Some((serial, shown)) = take(record) {
                Self::tell(&mut self.owed, window_id, record, (serial, at_ns, shown));
            }
        }
    }

    /// Owe window `window_id`, whose record is `record`, the fate of present
    /// `serial` at `at_ns`, unless it was told of a later one.
    fn tell(
        owed: &mut VecDeque<WindowEvent>,
        window_id: u64,
        record: &mut WindowRecord,
        (serial, at_ns, shown): (u64, u64, bool),
    ) {
        if serial > record.told {
            record.told = serial;
            owed.push_back(WindowEvent::FramePresented {
                window_id,
                serial,
                at_ns,
                shown,
            });
        }
    }

    /// Note that window `ipc`'s content was released, so it is awaiting its
    /// pixels again.
    ///
    /// A released window composites transparent — the desktop shows through —
    /// so "a frame carrying this window's own pixels reached the display" has
    /// stopped being true, and the record must stop claiming it. The window is
    /// announced again ([`report_on_screen`](Self::report_on_screen)) when
    /// the application answers the redraw its next showing sends and that
    /// frame lands, which is the only honest moment to say its pixels are
    /// back.
    pub fn content_released(&mut self, ipc: u64) {
        if let Some(record) = self.records.get_mut(&ipc) {
            record.first_frame = FirstFrame::Awaited;
        }
    }

    /// Every live served window, as `(window-channel id, compositor id)`
    /// pairs in channel-id order — how the embedder walks the served windows
    /// to find one belonging to a given app (resolving each id's owner
    /// through the window engine's attested records).
    pub fn served(&self) -> impl Iterator<Item = (u64, WindowId)> + '_ {
        self.records.iter().map(|(&ipc, record)| (ipc, record.wm))
    }

    /// Every live served window that hangs from no other, by window-channel
    /// id: the windows an application is asked to close, its popups going
    /// with them.
    pub fn top_level(&self) -> impl Iterator<Item = u64> + '_ {
        self.records
            .iter()
            .filter(|(_, record)| record.standing.parent().is_none())
            .map(|(&ipc, _)| ipc)
    }

    /// Number of live served windows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// `true` when no served window is live.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The cascade origin for the next opened window.
    fn next_origin(&self) -> Point {
        cascade_origin_for(self.opened)
    }

    /// Take the windows opened since the last call, each paired with the
    /// kernel-attested process that opened it.
    ///
    /// The owning application is named *after* the request that opened the
    /// window is served, because both halves of the answer — the task id an
    /// attested process ran as, and the desktop's own launch records — are
    /// borrowed for the duration of that serve pass. Draining leaves the
    /// list empty, so each window is offered for identification once.
    pub fn take_opened_owners(&mut self) -> Vec<(WindowId, ProcId)> {
        core::mem::take(&mut self.opened_owners)
    }

    /// Put a drained window back on the identification list because its
    /// application is still to be told, or its picture still being decoded.
    ///
    /// A window is otherwise offered for identification once. One of these
    /// keeps its place instead, so the pass the landing walk or decode drives
    /// identifies it — rather than the window wearing the shared application
    /// glyph, or none, for as long as it stays open.
    pub fn defer_identity(&mut self, wm: WindowId, owner: ProcId) {
        self.opened_owners.push((wm, owner));
    }

    /// Record the freshly opened window `ipc`, shown as `wm` and standing
    /// as `standing` says, having got as far as `first_frame`.
    fn insert(
        &mut self,
        ipc: u64,
        wm: WindowId,
        standing: Standing,
        owner: ProcId,
        first_frame: FirstFrame,
    ) {
        self.records.insert(
            ipc,
            WindowRecord {
                wm,
                standing,
                first_frame,
                retitled: false,
                sized: None,
                presented_extent: None,
                owner,
                armed: match standing {
                    Standing::Dialog(_) => Armed::Unseen,
                    Standing::TopLevel
                    | Standing::Popup(_)
                    | Standing::Tool(_)
                    | Standing::Attached(_)
                    | Standing::Layer
                    | Standing::OnDesktop { .. } => Armed::Always,
                },
                on_show: true,
                latched: None,
                queued: None,
                told: 0,
                origin: None,
                stacked: None,
                restacked: 0,
            },
        );
        self.by_wm.insert(wm, ipc);
        // One opened under a hidden owner, or while nobody can see the desktop, is told so
        // this turn, before its first frame, and need draw nothing until it can be seen.
        self.shown_seen = None;
    }

    /// The events telling each served window that went off show or came back
    /// since it was last told: on show is one the compositor shows while
    /// anybody can see the desktop, as `desktop` says, and one it does not show
    /// yet only because its first frame is awaited.
    ///
    /// So what hid a window never matters to what brings it back: a minimised
    /// one, the transients its owner took with it, and one minimised while the
    /// desktop was covered are each told as they are seen again, whichever of
    /// its family is given the keyboard.
    pub fn follow_shown(&mut self, desktop: bool, compositor: &Compositor) -> Vec<WindowEvent> {
        let generation = Some(compositor.shown_generation());
        if desktop != self.desktop_covered && generation == self.shown_seen {
            return Vec::new();
        }
        (self.desktop_covered, self.shown_seen) = (!desktop, generation);
        let mut told = Vec::new();
        for (&window_id, record) in &mut self.records {
            let awaited = record.first_frame == FirstFrame::Unpresented;
            let window = compositor.window(record.wm);
            let shown = desktop && window.is_some_and(|window| awaited || window.is_visible());
            if core::mem::replace(&mut record.on_show, shown) != shown {
                told.push(WindowEvent::Shown { window_id, shown });
            }
        }
        told
    }

    /// Window `ipc` is told it was minimised, which says that it is off show.
    fn note_minimized(&mut self, ipc: u64) {
        if let Some(record) = self.records.get_mut(&ipc) {
            record.on_show = false;
        }
    }

    /// The process the kernel attested owns the served window `ipc`.
    fn owner_of(&self, ipc: u64) -> Option<ProcId> {
        self.records.get(&ipc).map(|record| record.owner)
    }

    /// Forget the window `ipc`, returning its record when it was live.
    fn take(&mut self, ipc: u64) -> Option<WindowRecord> {
        let record = self.records.remove(&ipc)?;
        self.by_wm.remove(&record.wm);
        if self.worked_in == Some(ipc) {
            self.worked_in = None;
        }
        Some(record)
    }
}

/// The point of the screen `at` lies at on `work_area`, across and down from
/// its top left corner.
fn on_work_area(work_area: Rect, at: Point) -> Point {
    Point::new(
        work_area.left().saturating_add(at.x),
        work_area.top().saturating_add(at.y),
    )
}

/// The `opened`-th cascade slot (zero-based), in screen pixels: the diagonal
/// cascade from [`CASCADE_ORIGIN`], wrapping so late windows never walk off
/// screen.
///
/// A *slot*, not a placement: [`placed_outer`] is what a window actually
/// opens at, because a window big enough to overhang the work area from its
/// slot is pulled back onto it.
#[must_use]
pub fn cascade_origin_for(opened: u64) -> Point {
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
    // Wrapped modulo `CASCADE_WRAP`, so the value is always tiny.
    let step = (opened % CASCADE_WRAP as u64) as i32;
    Point::new(
        CASCADE_ORIGIN + step * CASCADE_STEP,
        CASCADE_ORIGIN + step * CASCADE_STEP,
    )
}

/// Where the `opened`-th served window of `outer` size actually opens: its
/// cascade slot, pulled fully onto `work_area`.
///
/// The one placement rule the session applies and a host-side observer (the
/// AW3/AW4 QEMU vertical's click script and screendump assertions) measures
/// against — never a re-derived guess.
///
/// The slot alone is a preference. A window big enough to overhang the work
/// area from it would open with its right and bottom edges off screen or
/// behind the taskbar, where the pointer cannot reach them — the invisible
/// resize edges among them, which is what made resizing look broken on every
/// window after the first. A window larger than the work area in an axis is
/// pinned to that axis's start, so the title bar and the leading edge stay
/// reachable whatever else is not.
#[must_use]
pub fn placed_outer(opened: u64, outer: (u32, u32), work_area: Rect) -> Rect {
    let slot = cascade_origin_for(opened);
    Rect::new(slot.x, slot.y, outer.0, outer.1).clamped_onto(work_area)
}

/// Apply a title-bar window-control command to `wm`'s lifecycle and return
/// the app-ward [`WindowEvent`] the session must deliver to the owning
/// client (or `None` when the command is purely window-manager-local, or
/// `wm` is not a served window, or the command does not apply).
///
/// This is the one place the four [`WindowControlKind`]s map to lifecycle,
/// so the live serve loop and the host tests drive the same rule. It has two
/// halves, and they answer to different owners:
///
/// * The **window-manager-local** half — minimise, put-to-back, size
///   toggle — is performed for *any* decorated window, a session-owned
///   dialog's as much as a served application's. The window manager owns
///   those, so a dialog the session paints itself must answer its own
///   title bar rather than having three of its four controls do nothing.
/// * The **app-ward** half is produced only for a served window, which is
///   the only kind with a client to tell.
///
/// Per control:
///
/// * [`Close`](WindowControlKind::Close) never destroys the window behind
///   the app's back — it returns a [`WindowEvent::CloseRequested`] so the
///   app tears down cooperatively (it decides when, having saved). On a
///   session-owned window it does nothing here: what closing means is the
///   owner's (a cancelled pick, a declined prompt), so the embedder routes
///   it.
/// * [`Minimize`](WindowControlKind::Minimize) hides the window and marks
///   its taskbar entry minimised, and returns a
///   [`WindowEvent::Minimized`] so the app may pause non-essential work.
/// * [`PutToBack`](WindowControlKind::PutToBack) restacks the window to the
///   bottom, with no app-ward event.
/// * [`SizeToggle`](WindowControlKind::SizeToggle) maximizes or restores
///   the window against `work_area` and returns a [`WindowEvent::Resized`]
///   carrying the new client size so the app re-lays-out; it yields `None`
///   (nothing changes) for a window that cannot maximize.
///
/// The caller delivers the returned event over the existing window path
/// (owner-validated by the engine); no new syscall and no ambient
/// authority are involved.
#[must_use]
pub fn window_control_event(
    control: WindowControlKind,
    wm: WindowId,
    work_area: Rect,
    shell: &mut DesktopShell,
    compositor: &mut Compositor,
    windows: &mut SessionWindows,
) -> Option<WindowEvent> {
    let resized = apply_window_control(control, wm, work_area, shell, compositor);
    // Only a served window has a window-channel id and an owning app.
    let window_id = windows.ipc_id(wm)?;
    match control {
        WindowControlKind::Close => {
            windows.note_close_pressed(window_id);
            Some(WindowEvent::CloseRequested { window_id })
        }
        WindowControlKind::Minimize => {
            windows.note_minimized(window_id);
            Some(WindowEvent::Minimized { window_id })
        }
        WindowControlKind::PutToBack => None,
        WindowControlKind::SizeToggle => resized.map(|(state, client)| {
            windows.note_sized(window_id, state, (client.width, client.height));
            WindowEvent::Resized {
                window_id,
                width_px: client.width,
                height_px: client.height,
                state,
            }
        }),
    }
}

/// The [`WindowEvent::Resized`] owed to the app owning `wm` for one sample of
/// an interactive resize drag, or for the drag's end.
///
/// A drag is held to its window's range as it goes, so a range restated
/// mid-drag binds the next sample; only the axis a drag is not moving is left
/// where it was, so an `ended` drag is first held wholly inside the range, and
/// the size settled on is the one it lands at, announced like any other new
/// size once the application has drawn at it. `None` for a window the session
/// does not serve.
#[must_use]
pub fn resize_drag_event(
    wm: WindowId,
    ended: bool,
    shell: &DesktopShell,
    compositor: &mut Compositor,
    windows: &mut SessionWindows,
) -> Option<WindowEvent> {
    if ended {
        compositor.hold_window_in_size_range(wm, shell.work_area(compositor));
        return settled_size_event(wm, compositor, windows);
    }
    let window_id = windows.ipc_id(wm)?;
    let client = compositor.window_client_rect(wm)?;
    Some(WindowEvent::Resized {
        window_id,
        width_px: client.width,
        height_px: client.height,
        state: compositor.window(wm)?.size_state(),
    })
}

/// The [`WindowEvent::Resized`] owed to the app owning `wm` for the size and
/// state it has settled at — a resize drag let go, or a move that took it
/// out of maximization — recorded to be announced once a frame drawn at that
/// size is on screen. `None` for a window the session does not serve.
#[must_use]
pub fn settled_size_event(
    wm: WindowId,
    compositor: &Compositor,
    windows: &mut SessionWindows,
) -> Option<WindowEvent> {
    let window_id = windows.ipc_id(wm)?;
    let client = compositor.window_client_rect(wm)?;
    let state = compositor.window(wm)?.size_state();
    windows.note_sized(window_id, state, (client.width, client.height));
    Some(WindowEvent::Resized {
        window_id,
        width_px: client.width,
        height_px: client.height,
        state,
    })
}

/// The [`WindowEvent::ToolMoved`] owed to the app owning tool window `wm` for
/// one sample of a move, or its end, with the pointer at `pointer`: over the
/// parent's client area where nothing but the tool window itself is drawn
/// above it there, else elsewhere. `None` for anything but a tool window.
#[must_use]
pub fn tool_move_event(
    wm: WindowId,
    ended: bool,
    pointer: Point,
    compositor: &Compositor,
    windows: &SessionWindows,
) -> Option<WindowEvent> {
    let (window_id, parent) = tool_window(wm, windows)?;
    let over = compositor
        .window_client_rect(parent)
        .filter(|client| {
            client.contains(pointer) && compositor.window_at_except(pointer, wm) == Some(parent)
        })
        .and_then(|client| {
            Some(ToolOver::Parent {
                x: u32::try_from(pointer.x - client.left()).ok()?,
                y: u32::try_from(pointer.y - client.top()).ok()?,
            })
        })
        .unwrap_or(ToolOver::Elsewhere);
    Some(WindowEvent::ToolMoved {
        window_id,
        over,
        ended,
    })
}

/// The [`WindowEvent::ToolMoved`] owed to the app owning tool window `wm`
/// when the seat takes its move away: over, and let go over nothing, so a
/// dock the move marked is cleared and nothing docks.
#[must_use]
pub fn tool_move_abandoned_event(wm: WindowId, windows: &SessionWindows) -> Option<WindowEvent> {
    let (window_id, _) = tool_window(wm, windows)?;
    Some(WindowEvent::ToolMoved {
        window_id,
        over: ToolOver::Elsewhere,
        ended: true,
    })
}

/// Tool window `wm`'s protocol id and the window it belongs to, or `None`
/// for any other window.
fn tool_window(wm: WindowId, windows: &SessionWindows) -> Option<(u64, WindowId)> {
    let window_id = windows.ipc_id(wm)?;
    match windows.records.get(&window_id)?.standing {
        Standing::Tool(parent) => Some((window_id, parent)),
        Standing::TopLevel
        | Standing::Popup(_)
        | Standing::Dialog(_)
        | Standing::Attached(_)
        | Standing::Layer
        | Standing::OnDesktop { .. } => None,
    }
}

/// Perform the window-manager-local half of a title-bar command on the
/// decorated window `wm`, reporting the new size state and client
/// rectangle where the command resized it.
fn apply_window_control(
    control: WindowControlKind,
    wm: WindowId,
    work_area: Rect,
    shell: &mut DesktopShell,
    compositor: &mut Compositor,
) -> Option<(WindowSizeState, Rect)> {
    match control {
        // Closing is never the window manager's to do: a served window's
        // client tears itself down, and a session-owned window's owner
        // decides what its dismissal means.
        WindowControlKind::Close => None,
        WindowControlKind::Minimize => {
            shell.minimize_window(compositor, wm);
            None
        }
        WindowControlKind::PutToBack => {
            compositor.lower(wm);
            None
        }
        WindowControlKind::SizeToggle => compositor.toggle_window_size(wm, work_area),
    }
}

/// The app-ward [`WindowEvent`] a secondary press on `wm`'s title-bar
/// `control` must be delivered as, or `None` when the gesture means
/// nothing here.
///
/// It is deliberately narrow: only the close control carries an alternate
/// meaning — a request the app interprets for itself (a file manager steps
/// up a folder rather than closing) — and the session performs no window
/// action of its own for it, so an app that ignores the event sees nothing
/// change. A press on any other control, or on a window the session itself
/// owns (the trusted picker, the greeter), has no owning app to tell and
/// yields `None`.
#[must_use]
pub fn window_control_alternate_event(
    control: WindowControlKind,
    wm: WindowId,
    windows: &mut SessionWindows,
) -> Option<WindowEvent> {
    let window_id = windows.ipc_id(wm)?;
    match control {
        WindowControlKind::Close => {
            windows.note_close_pressed(window_id);
            Some(WindowEvent::AlternateCloseRequested { window_id })
        }
        WindowControlKind::Minimize
        | WindowControlKind::PutToBack
        | WindowControlKind::SizeToggle => None,
    }
}

/// Give every window opened since the last pass the title-bar icon of the
/// application that opened it.
///
/// `windows` supplies each freshly opened compositor window paired with the
/// kernel-attested process that opened it, `task_of` resolves that process
/// to the task id the desktop's launch records are keyed by, and `launched`
/// is those records. Nothing an application sent is consulted, so no
/// program can wear another's identity. The icon bar's own slot resolves
/// its picture from the same bundle through the same cache
/// ([`AppBarService::slots`](crate::apps::AppBarService::slots)), so the
/// two surfaces cannot show different applications.
///
/// A window whose owner carries no attested application identity, or whose
/// bundle the installed-store index cannot resolve, is left with no identity,
/// so its title keeps the whole band rather than wearing a badge for an
/// application that cannot be named; one opened before the walk that fills the
/// index has ended is offered again, since the walk may yet find its bundle.
/// An identified bundle whose declared artwork is absent,
/// refused, or undecodable keeps the identity and loses only the picture,
/// falling back to the shared application-bundle artwork and then to the
/// built-in glyph. Resolution never fails a window; it is already open.
///
/// The icon is resolved through the session's one artwork cache at the
/// title band's own pixel side, so a second window of the same application
/// costs a lookup rather than a read and a decode.
pub fn resolve_window_identities<F>(
    shell: &mut DesktopShell,
    compositor: &mut Compositor,
    windows: &mut SessionWindows,
    bundles: &BundleIndex,
    app_of: F,
) where
    F: Fn(ProcId) -> Option<AttestedApp>,
{
    for (wm, owner) in windows.take_opened_owners() {
        let Some(app) = app_of(owner) else {
            continue;
        };
        // An undecorated window draws no identity slot and reports no side,
        // so there is nothing to resolve for it.
        let Some(side) = compositor.window_title_icon_side(wm) else {
            continue;
        };
        let Some(bundle) = bundles.path_of(&app) else {
            if !bundles.is_whole() {
                windows.defer_identity(wm, owner);
            }
            continue;
        };
        let (artwork, pending) = bundle_artwork(shell, bundle, side);
        compositor.set_window_identity(wm, IconKind::AppBundle, artwork);
        // The band stores the picture rather than drawing it from the cache,
        // so a decode still in flight has to be asked for again; the second
        // pass is a cache hit. A window already gone asks for nothing and so
        // is never re-queued.
        if pending {
            windows.defer_identity(wm, owner);
        }
    }
}

/// The picture at `side` pixels for the application installed at the
/// `bundle` directory, resolved through the session's one artwork cache.
///
/// `bundle` is the bundle *directory* of the application the kernel attested
/// owns the window, never a path an application sent, so the artwork layer
/// reads and validates its manifest itself — the same bundle tier a
/// file-manager tile resolves through, not a second reading of it here.
///
/// `side` is the pixel side of the slot that draws it — the window's title
/// band or the bar's task slot — so the artwork is rasterised at exactly the
/// size drawn, and a slot that has already asked for that size is served
/// from the cache. The shipped application-bundle artwork stands in for an
/// application declaring no icon of its own; `None` when neither reads or
/// decodes, leaving the slot on its built-in glyph.
/// The second half of the answer is whether the decode is still in flight, so
/// the caller knows to ask again rather than leaving the slot on its glyph.
pub(crate) fn bundle_artwork(
    shell: &mut DesktopShell,
    bundle: &str,
    side: u32,
) -> (Option<Surface>, bool) {
    let (cache, resolver) = shell.artwork_parts();
    let request = IconRequest::bundle(IconKind::AppBundle, bundle);
    match cache.owned_artwork(resolver, request, side) {
        ArtworkOutcome::Ready(artwork) => (Some(artwork), false),
        ArtworkOutcome::Refused => (None, false),
        ArtworkOutcome::Pending => (None, true),
    }
}

/// What the screensaver's requests need from the session that serves them:
/// the desktop's settings as they stand, which a preview is read over,
/// whether this session has the screen rather than standing behind another
/// user's, and the savers it offers.
#[derive(Copy, Clone)]
pub struct ScreensaverServe<'a> {
    /// The desktop's settings.
    pub settings: &'a DesktopSettings,
    /// Whether the screen is this session's to cover.
    pub owns_screen: bool,
    /// The screensavers the desktop offers.
    pub savers: &'a SaverCatalog,
}

/// The compositor's side of a window's presented frames, which
/// [`WindowServer::latch`](tairix_window::WindowServer::latch) shows once a
/// desktop frame.
pub struct FrameShow<'a> {
    /// The desktop shell, which maps a window on its first frame.
    pub shell: &'a mut DesktopShell,
    /// The compositor the frames are converted into.
    pub compositor: &'a mut Compositor,
    /// The session's served-window bookkeeping.
    pub windows: &'a mut SessionWindows,
    /// Whether a surface the user must answer holds the seat, so a window
    /// first shown now goes beneath it.
    pub seat_held: bool,
}

impl FrameShow<'_> {
    /// Window `window_id`, where it is attached to the desktop, taken where
    /// its application has it next, now that the frame to be shown there is.
    fn moved_with_frame(&mut self, window_id: u64) {
        let Some(record) = self.windows.records.get_mut(&window_id) else {
            return;
        };
        let Standing::OnDesktop { ref mut at, next } = record.standing else {
            return;
        };
        if core::mem::replace(at, next) != next {
            let work_area = self.shell.work_area(self.compositor);
            self.compositor
                .move_window(record.wm, on_work_area(work_area, next));
        }
    }
}

#[cfg(test)]
impl ShellWindowHost<'_> {
    /// Show a frame of `frame`'s bytes through this bridge's own parts, as the
    /// latch shows one.
    pub(crate) fn window_presented(
        &mut self,
        window_id: u64,
        surface: &DisplayMode,
        frame: &[u8],
        damage: &DamageList,
    ) -> Result<(), Errno> {
        let whole = Rect::new(0, 0, surface.width_px, surface.height_px);
        let mut changed = Region::new();
        tairix_display::add_damage(&mut changed, damage.rects(), whole);
        tairix_window::FrameHost::window_presented(
            &mut FrameShow {
                shell: &mut *self.shell,
                compositor: &mut *self.compositor,
                windows: &mut *self.windows,
                seat_held: self.seat_held,
            },
            window_id,
            surface,
            &tests::shared_frame(frame),
            &changed,
        )
    }
}

impl tairix_window::FrameHost for FrameShow<'_> {
    fn window_presented(
        &mut self,
        window_id: u64,
        surface: &DisplayMode,
        frame: &SharedFrame,
        damage: &Region,
    ) -> Result<(), Errno> {
        let Some(record) = self.windows.records.get(&window_id) else {
            return Err(Errno::NotFound);
        };
        let wm = record.wm;
        self.compositor
            .show_client_frame(wm, frame.clone(), surface, damage)?;
        self.moved_with_frame(window_id);
        // A shown frame is what the frame-report gate classifies.
        if !self.windows.presented.contains(&window_id) {
            self.windows.presented.push(window_id);
        }
        // A window that never presented is mapped before the frame first
        // carrying it is composed. A released one awaiting its pixels again
        // is left as the user left it, minimised or not.
        let map = self
            .windows
            .records
            .get_mut(&window_id)
            .is_some_and(|record| {
                record.presented_extent = Some((surface.width_px, surface.height_px));
                let unpresented = record.first_frame == FirstFrame::Unpresented;
                if matches!(
                    record.first_frame,
                    FirstFrame::Unpresented | FirstFrame::Awaited
                ) {
                    record.first_frame = FirstFrame::Painted;
                }
                unpresented
            });
        // Beneath a surface holding the seat, and without the keyboard, so
        // nothing can open its way into the keys typed at a prompt.
        if map {
            if self.seat_held {
                self.shell.map_window_behind(self.compositor, wm);
            } else {
                self.shell.map_window(self.compositor, wm);
            }
        }
        Ok(())
    }

    fn view_presented(
        &mut self,
        window_id: u64,
        _view: &WindowView,
        surface: &DisplayMode,
        frame: &[u8],
        damage: &DamageList,
    ) -> Result<(), Errno> {
        let record = self
            .windows
            .records
            .get(&window_id)
            .ok_or(Errno::NotFound)?;
        self.compositor
            .present_window_view(record.wm, surface, frame, damage)?;
        self.moved_with_frame(window_id);
        Ok(())
    }

    fn frame_refused(&mut self, window_id: u64, serial: u64, errno: Errno, first: bool) {
        self.windows.frames_unseen(window_id, serial);
        if !first {
            return;
        }
        tairix_log::log(
            self.shell.audit(),
            &tairix_log::Event {
                level: tairix_log::Level::Warn,
                id: FRAME_REFUSED,
                message: FRAME_REFUSED_MESSAGE,
                fields: &[
                    Field {
                        key: "window",
                        value: FieldValue::UnsignedInt(window_id),
                    },
                    Field {
                        key: "reason",
                        value: FieldValue::SignedInt(i64::from(errno.as_i32())),
                    },
                ],
            },
        );
    }

    fn frame_latched(&mut self, window_id: u64, serial: u64) {
        self.windows.frame_latched(window_id, serial);
    }
}

/// The [`WindowHost`] bridge one serve pass borrows: the desktop shell,
/// the compositor, the session's window table, and the trusted picker
/// slot a validated `PickFile` opens.
///
/// [`WindowHost`]: tairix_window::WindowHost
pub struct ShellWindowHost<'a> {
    /// The desktop shell (taskbar, focus, window list).
    pub shell: &'a mut DesktopShell,
    /// The compositor the windows are composed into.
    pub compositor: &'a mut Compositor,
    /// The session's served-window bookkeeping.
    pub windows: &'a mut SessionWindows,
    /// The session's picks ([`SessionPicker`] in production): a validated
    /// `PickFile` opens one, and a closing window takes its own pick down with
    /// it.
    pub picker: &'a mut dyn PickerSlot,
    /// The session's icon-bar service
    /// ([`AppBarService`](crate::apps::AppBarService) in production): a
    /// validated icon-bar declaration lands here.
    pub apps: &'a mut dyn AppBarBridge,
    /// The seat's one menu chain, which a validated `OpenMenu` brings up.
    pub menu: &'a mut MenuChain,
    /// Whether a surface a menu may not displace holds the seat — the screen
    /// lock, a system-modal prompt, or a picker while the keyboard is in it. An
    /// accepted open is answered `SeatBusy` rather than drawing over one.
    ///
    /// Resolved by the session, which owns all of them; the host is handed the
    /// answer rather than reaching for each in turn.
    pub seat_held: bool,
    /// What a screensaver preview is read over and shown on, for a bridge that
    /// serves requests; `None` for one that only tears windows down, which
    /// shows nothing.
    pub screensaver: Option<ScreensaverServe<'a>>,
    /// How a hand-over's document authority reaches the instance that will
    /// show it — the session's own three-syscall relay in production.
    pub relay: &'a mut dyn DocumentRelay,
    /// The desktop's shipped-wallpaper service: the catalog a browsing
    /// application lists, and the previews it asks the session to render
    /// because it holds no authority to read or decode a picture itself.
    pub wallpapers: &'a mut dyn WallpaperService,
    /// The cursor sets this desktop offers, in the order a chooser lists
    /// them — what the settings application's pointer row is built from,
    /// because it holds no authority to read the store either.
    ///
    /// A plain slice rather than a seam: the session listed the store once
    /// at bring-up and holds the answer, so relaying it needs no policy
    /// worth testing apart from the engine's own.
    pub cursor_sets: &'a [CursorSetName],
    /// The session's one clipboard, which only the window holding the
    /// keyboard may set or read.
    pub clipboard: &'a mut dyn ClipboardService,
    /// The system authorisation prompt a validated `Authorise` puts up, for a
    /// bridge that serves requests; `None` for one that only tears windows
    /// down, which asks nothing.
    pub authorise: Option<AuthoriseDesk<'a>>,
    /// Which documents folder each application's manifest names, and where
    /// an accepted request goes to be carried out off the loop
    /// ([`NoDocuments`](crate::documents::NoDocuments) for a bridge that only
    /// tears windows down).
    pub documents: &'a mut dyn DocumentsFolders,
    /// The RISC OS application registry, and where a RISC OS launch goes to
    /// be carried out off the loop ([`NoRiscOs`](crate::riscos::NoRiscOs)
    /// for a bridge that only tears windows down).
    pub riscos: &'a mut dyn RiscOsHost,
    /// What the installed bundles' signed manifests attest, which decides
    /// who may open what only a hosted desktop may (an empty index for a
    /// bridge that only tears windows down, which admits nobody).
    pub manifests: &'a BundleIndex,
}

/// The [`LaunchHost`] a hand-over resolves through: the engine's own routes,
/// plus the session's relay and its shell for the raise.
///
/// So a hand-over and the desktop's own launches take the *same* decision
/// ([`resolve_launch`]) rather than each carrying its own ladder.
struct DeskReach<'a, 'b> {
    desk: &'a mut dyn HandOverDesk,
    host: &'a mut ShellWindowHost<'b>,
    /// What the instance reached may bring forward.
    activation: Activation,
}

impl LaunchHost for DeskReach<'_, '_> {
    fn queue_open_target(&mut self, app: ProcId, target: LaunchTarget<'_>) -> bool {
        // A refused relay delegates nothing, so the launch falls back to a
        // fresh process, which still has the document.
        let relay = &mut *self.host.relay;
        self.desk
            .hand_over(app, self.activation, &mut || open_entry(target, relay, app))
    }

    fn ask_default(&mut self, app: ProcId) -> bool {
        self.desk.ask_default(app, self.activation)
    }

    fn raise_recent_window(&mut self, app: ProcId) -> bool {
        let Some(wm) = self
            .desk
            .recent_window(app)
            .and_then(|ipc| self.host.windows.wm_id(ipc))
        else {
            return false;
        };
        // Reached either way: a withheld raise must not read as an instance
        // missing, or the caller would start a second one.
        self.activation == Activation::Withheld
            || self.host.shell.raise_window(self.host.compositor, wm)
    }
}

impl ShellWindowHost<'_> {
    /// The chain model an application's menu `menu` over its window
    /// `window_id` shows.
    ///
    /// The information row's text is the session's, from the bundle's signed
    /// manifest, so an application cannot state an identity that is not its
    /// own — and a process with nothing attesting one gets no information row
    /// at all rather than a fabricated panel.
    /// The model `client`'s chain for `owner` shows `menu` as: a window's with
    /// the information row its application declared, a hosted slot's with the
    /// desktop's own, its host's signed manifest naming the guest it hosts.
    fn app_menu_model(
        &self,
        client: ProcId,
        owner: MenuOwner,
        menu: &AppMenu,
    ) -> Result<ChainModel, Errno> {
        let slot_id = match owner {
            MenuOwner::Window(window_id) => return Ok(self.window_menu(window_id, menu)),
            MenuOwner::Slot(slot_id) => slot_id,
        };
        let identity = self.apps.attested_identity(client).ok_or(Errno::NotFound)?;
        let guest = self
            .apps
            .hosted_label(client, slot_id)
            .ok_or(Errno::NotFound)?;
        let mut model = ChainModel::from_app_menu(menu.title(), menu, None);
        model.push(ChainRow::info(
            MenuItem::new(INFO_ROW_LABEL).with_group_break(true),
            hosted_about_sheet(&identity, &guest),
        ));
        self.apps.source_sheet(client, &mut model);
        Ok(model)
    }

    /// The size, in physical pixels, of `owner`'s window `window_id`, where it
    /// may be lent to `owner`'s chain as a row's child: a top-level window of
    /// the chain's own application that is not the one the chain hangs from.
    fn lendable(&self, owner: MenuOwner, window_id: u64) -> Option<(u32, u32)> {
        if owner.window() == Some(window_id) {
            return None;
        }
        let record = self.windows.records.get(&window_id)?;
        if record.standing != Standing::TopLevel {
            return None;
        }
        let bounds = self.compositor.window(record.wm)?.bounds();
        Some((bounds.width, bounds.height))
    }

    fn window_menu(&self, window_id: u64, menu: &AppMenu) -> ChainModel {
        let sheet = self.windows.owner_of(window_id).and_then(|owner| {
            let identity = self.apps.attested_identity(owner)?;
            let mut sheet = about_sheet(&identity);
            if let Some(bundle) = self.apps.attested_bundle(owner) {
                sheet.set_source(RowIcon::Bundle(bundle));
            }
            Some(sheet)
        });
        ChainModel::from_app_menu(menu.title(), menu, sheet.as_ref())
    }

    /// Restate `owner`'s icon-bar menu from the declaration `bar` it now
    /// makes, if that menu's chain is up: a row chosen with it kept up is
    /// answered by the application declaring what the choice changed. A
    /// declaration offering no menu any longer closes it.
    fn follow_app_bar_menu(&mut self, owner: ProcId, bar: &AppBar) {
        let shown = match self.menu.owner() {
            Some(
                shown @ ChainOwner::Bar(MenuSubject::App {
                    owner: declared, ..
                }),
            ) if *declared == owner => shown.clone(),
            _ => return,
        };
        let Some(identity) = self.apps.attested_identity(owner) else {
            self.menu.dismiss();
            return;
        };
        let mut model = app_menu(&identity.name, &bar.menu, &identity);
        self.apps.source_sheet(owner, &mut model);
        let to = ChainOwner::Bar(MenuSubject::App {
            owner,
            revision: bar.revision,
        });
        let geom = chain_geometry(self.shell.session(), self.compositor);
        if self.menu.restate(&shown, to, model, &geom).is_err() {
            self.menu.dismiss();
        }
    }

    /// `titled` applied to whom `owner`'s windows speak for: its bundle's
    /// signed title, never anything the process says, and one claiming the
    /// desktop's own word by its bundle path instead.
    fn titled_by(&self, owner: ProcId, titled: impl FnOnce(Speaker<'_>) -> String) -> String {
        let identity = self.apps.attested_identity(owner);
        let bundle = self.apps.attested_bundle(owner);
        let speaker = match (&identity, &bundle) {
            (Some(identity), Some(bundle)) => app_speaker(&identity.name, bundle),
            _ => Speaker::App("an unidentified program"),
        };
        titled(speaker)
    }

    /// The client extent a dialog asking for `asked` opens at: no larger than
    /// the work area holds inside a dialog's frame.
    fn dialog_extent(&self, (width, height): (u32, u32)) -> (u32, u32) {
        let insets = WindowFrame::dialog().insets(self.compositor.scale(), self.compositor.theme());
        let area = self.shell.work_area(self.compositor);
        let fit = |side: u32, room: u32, frame: u32| side.min(room.saturating_sub(frame).max(1));
        (
            fit(width, area.width, insets.left.saturating_add(insets.right)),
            fit(
                height,
                area.height,
                insets.top.saturating_add(insets.bottom),
            ),
        )
    }

    /// Refuse unless `window_id` holds the keyboard and is the window the
    /// user last pressed a key or a button in: a window that took the
    /// keyboard by opening has had nothing from the user yet.
    fn require_user(&self, window_id: u64) -> Result<(), Errno> {
        if self.windows.focused(self.shell) == Some(window_id) && self.windows.worked_in(window_id)
        {
            Ok(())
        } else {
            Err(Errno::PermissionDenied)
        }
    }

    /// A hand-over to `handler` through its entry binary `run_path`: what
    /// `target` names, with the registry's resources and a document's
    /// claimant, accepted for the file worker to open what it boots and the
    /// session to start the bundle where none runs.
    ///
    /// The caller's delegation is redeemed here, so it is the session's to
    /// hand on whatever follows; a launch the registry cannot serve is
    /// refused with that descriptor let go. A folder is taken only as the
    /// application it was handed as: the place the kernel tells it is at must
    /// be called the name handed, and that an application's. It registers its
    /// application only from the file surface: any other caller's runs as
    /// handed, registered nowhere, so it can never become a document's
    /// claimant, and that is audited. A registered document comes only from
    /// the file surface, the one caller the registry's keys are told, since
    /// its claimant's folder goes on with the session's own authority.
    fn riscos_hand_over(
        &mut self,
        desk: &mut dyn HandOverDesk,
        (caller, app): (ProcId, Option<&AttestedApp>),
        run_path: &str,
        handler: &registry::Handler,
        target: &HandOverTarget,
    ) -> Result<HandOverOutcome, Errno> {
        enum Handed<'a> {
            Folder(&'a HandOverApplication),
            Document(&'a HandOverDocument),
        }
        let (handed, claimant) = match target {
            HandOverTarget::Application(folder) => (Handed::Folder(folder), None),
            HandOverTarget::Document(document) => (Handed::Document(document), None),
            HandOverTarget::RegisteredDocument {
                document,
                application,
            } => {
                if !app.is_some_and(|app| self.riscos.is_file_surface(app)) {
                    self.relay.decline(document.grant.get(), caller);
                    self.note_riscos_refused(app, "a registered document's run");
                    return Err(Errno::PermissionDenied);
                }
                (Handed::Document(document), Some(*application))
            }
            HandOverTarget::Bare | HandOverTarget::Pane(_) => return Err(Errno::OutOfRange),
        };
        let grant = match handed {
            Handed::Folder(folder) => folder.grant,
            Handed::Document(document) => document.grant,
        };
        let fd = self.relay.redeem(grant.get(), caller)?;
        let launched = match handed {
            Handed::Folder(folder) => {
                let path = match self.relay.path_of(fd) {
                    Ok(path) => path,
                    Err(err) => {
                        self.relay.close(fd);
                        return Err(err);
                    }
                };
                let leaf = tairix_path::leaf_name(&path);
                if leaf != folder.name.as_str() || !tairix_abi::fs::is_riscos_application_name(leaf)
                {
                    self.relay.close(fd);
                    self.note_riscos_refused(app, "a folder not the RISC OS application named");
                    return Err(Errno::OutOfRange);
                }
                let registers = app.is_some_and(|app| self.riscos.is_file_surface(app));
                if !registers {
                    self.note_riscos_refused(app, "a RISC OS application's registration");
                }
                registry::Launched::Application {
                    path,
                    name: folder.name,
                    writable: folder.writable,
                    registers,
                }
            }
            Handed::Document(document) => registry::Launched::Document {
                name: document.name,
                writable: document.writable,
                claimant,
            },
        };
        let home = self.riscos.home().map(String::from);
        let accepted = self
            .riscos
            .registry()
            .launch_of(handler, home.as_deref(), launched);
        let (boots, run) = match accepted {
            Ok(accepted) => accepted,
            Err(err) => {
                self.relay.close(fd);
                return Err(err);
            }
        };
        let activation = self.hand_over_activation(desk, caller);
        let running = self.apps.resident(&handler.bundle);
        let ask = LaunchAsk {
            run_path: String::from(run_path),
            running,
            activation,
            boots,
            target: run,
        };
        self.riscos.launch(ask, fd);
        Ok(if running.is_some() {
            HandOverOutcome::Reached
        } else {
            HandOverOutcome::Started
        })
    }

    /// Record that the application `app` the kernel attests asked was
    /// refused the RISC OS request `asked`.
    fn note_riscos_refused(&self, app: Option<&AttestedApp>, asked: &str) {
        registry::note_refused(
            self.shell.audit(),
            app.map_or("", AttestedApp::bundle_id),
            asked,
        );
    }

    /// What a hand-over `caller` asked for may bring forward: one raise, while
    /// nothing holds the seat and the user is working in one of the caller's
    /// windows or holds the activation a gesture at it minted (an icon-bar
    /// choice, an alert's answer), which `desk` spends here.
    ///
    /// Only a user's gesture mints one, it is spent once, and it is void once
    /// the keyboard moves, so it lends no more than the caller's own raise.
    fn hand_over_activation(&self, desk: &mut dyn HandOverDesk, caller: ProcId) -> Activation {
        if self.seat_held || self.shell.drag_active() {
            return Activation::Withheld;
        }
        let focus = self.focused_window();
        let working = focus.is_some_and(|window| {
            self.windows.owner_of(window) == Some(caller) && self.windows.worked_in(window)
        });
        if working || desk.spend_activation(caller, focus) {
            Activation::Granted { focus }
        } else {
            Activation::Withheld
        }
    }

    /// Record a refused reveal asked for by `caller`.
    fn note_reveal_refused(&self, caller: ProcId, reason: &'static str) {
        let caller = self.apps.attested_identity(caller);
        tairix_log::log(
            self.shell.audit(),
            &tairix_log::Event {
                level: tairix_log::Level::Warn,
                id: REVEAL_REFUSED,
                message: REVEAL_REFUSED_MESSAGE,
                fields: &[
                    Field {
                        key: "caller",
                        value: FieldValue::Str(caller.as_ref().map_or("", |app| app.name.as_str())),
                    },
                    Field {
                        key: "reason",
                        value: FieldValue::Str(reason),
                    },
                ],
            },
        );
    }

    /// Record what became of the folder `caller` named for a dropped save:
    /// taken, or refused for `reason`. The folder's path is the user's, and
    /// stays out of the record.
    fn note_save_into(&self, caller: ProcId, outcome: Result<(), &'static str>) {
        let caller = self.apps.attested_identity(caller);
        let caller = Field {
            key: "caller",
            value: FieldValue::Str(caller.as_ref().map_or("", |app| app.name.as_str())),
        };
        let (level, id, message, reason) = match outcome {
            Ok(()) => (
                tairix_log::Level::Info,
                SAVE_INTO_TAKEN,
                SAVE_INTO_TAKEN_MESSAGE,
                None,
            ),
            Err(reason) => (
                tairix_log::Level::Warn,
                SAVE_INTO_REFUSED,
                SAVE_INTO_REFUSED_MESSAGE,
                Some(reason),
            ),
        };
        let reason = reason.map(|reason| Field {
            key: "reason",
            value: FieldValue::Str(reason),
        });
        let fields = [Some(caller), reason];
        let fields: Vec<Field<'_>> = fields.into_iter().flatten().collect();
        tairix_log::log(
            self.shell.audit(),
            &tairix_log::Event {
                level,
                id,
                message,
                fields: &fields,
            },
        );
    }

    /// What window `wm`'s frame being declared anew came to: `None`, a
    /// window with no frame to hold it, is refused; a client resized to keep
    /// a maximized window's place is told its new size.
    fn owe_reframed(&mut self, wm: WindowId, reframed: Option<Reframed>) -> Result<(), Errno> {
        match reframed.ok_or(Errno::NotSupported)? {
            Reframed::Framed => Ok(()),
            Reframed::Resized(client) => {
                let state = self
                    .compositor
                    .window(wm)
                    .map_or(WindowSizeState::Restored, Window::size_state);
                self.windows.owe_resized([(wm, state, client)]);
                Ok(())
            }
        }
    }

    /// Record `(id, message)` for window `window_id`, naming the application
    /// `owner` as its manifest attests.
    fn note_window(
        &self,
        (id, message): (EventId, &'static str),
        (owner, window_id): (Option<ProcId>, u64),
    ) {
        let name = owner.and_then(|owner| self.apps.attested_identity(owner));
        tairix_log::log(
            self.shell.audit(),
            &tairix_log::Event {
                level: tairix_log::Level::Info,
                id,
                message,
                fields: &[
                    Field {
                        key: "caller",
                        value: FieldValue::Str(name.as_ref().map_or("", |app| app.name.as_str())),
                    },
                    Field {
                        key: "window",
                        value: FieldValue::UnsignedInt(window_id),
                    },
                ],
            },
        );
    }

    /// Record a refused window request, naming the caller by the process and
    /// bundle the kernel attests as well as by the name its bar slot shows,
    /// which another application may share.
    fn note_window_refused(
        &self,
        (id, message): (EventId, &'static str),
        (caller, window_id): (Option<ProcId>, u64),
        reason: &'static str,
    ) {
        let name = caller.and_then(|caller| self.apps.attested_identity(caller));
        let bundle = caller.and_then(|caller| self.apps.attested_bundle(caller));
        let mut hex = [0u8; tairix_abi::PROC_ID_HEX_LEN];
        let process = caller.map_or("", |caller| caller.write_hex(&mut hex));
        tairix_log::log(
            self.shell.audit(),
            &tairix_log::Event {
                level: tairix_log::Level::Warn,
                id,
                message,
                fields: &[
                    Field {
                        key: "caller",
                        value: FieldValue::Str(name.as_ref().map_or("", |app| app.name.as_str())),
                    },
                    Field {
                        key: "process",
                        value: FieldValue::Str(process),
                    },
                    Field {
                        key: "bundle",
                        value: FieldValue::Str(bundle.as_deref().unwrap_or("")),
                    },
                    Field {
                        key: "window",
                        value: FieldValue::UnsignedInt(window_id),
                    },
                    Field {
                        key: "reason",
                        value: FieldValue::Str(reason),
                    },
                ],
            },
        );
    }

    /// Why the seat cannot carry a chain for window `window_id` right now, if
    /// it cannot: a held window opens none, as it takes no input.
    fn seat_refusal(&self, window_id: u64) -> Option<MenuRefusal> {
        // A carried drag owns the press still held; a menu opened under it
        // would take the release that drops the drag.
        seat_menu_refusal(
            self.compositor.screen_rect(),
            self.seat_held || self.shell.drag_active() || self.windows.is_held(window_id),
        )
    }
}

/// Why the seat cannot carry a menu chain on a `screen`, with `seat_held`
/// saying whether a surface the chain may not displace has the seat:
/// [`seat_held`] for an application's chain, [`seat_modal`] for the desktop's.
///
/// One rule for every chain, whoever asked for it, so a menu cannot appear over
/// a lock screen or a prompt by arriving from the other direction, nor an
/// application's over the trusted picker while it holds the keyboard. Drawing
/// over one would take the seat's grab away from a password field or a file
/// choice the user is making.
#[must_use]
pub fn seat_menu_refusal(screen: Rect, seat_held: bool) -> Option<MenuRefusal> {
    if screen.is_empty() {
        return Some(MenuRefusal::NoDisplay);
    }
    if seat_held {
        return Some(MenuRefusal::SeatBusy);
    }
    None
}

/// Whether a surface holding the whole seat is up — the screen lock or a
/// system-modal prompt — which nothing opens over.
///
/// The session's own surfaces the user opens — the bar's and the backdrop's
/// menus, the program library — open over anything less. A pick holds only
/// the window that asked for it, so one opens over a picker, takes the
/// keyboard while it is up and leaves it with the picker as it closes, and only
/// this refuses a pick.
#[must_use]
pub fn seat_modal(
    lock: &ScreenLock,
    (confirm, elevate, resolution): (&ConfirmPrompt, &AuthorisePrompt, &ResolutionPrompt),
) -> bool {
    lock.is_locked() || confirm.wm_id().is_some() || elevate.is_up() || resolution.is_open()
}

/// Whether an application may not take the seat: a [`seat_modal`] surface is
/// up, or a picker or its question has the keyboard — the window with it
/// being `focused` — which only the user takes from it.
///
/// One definition, because every request of an application's to come
/// forward, take the keyboard, open a menu, start a drag or open a popup
/// consults it. A pick holds only its requester otherwise, as an owner-modal
/// dialog does, so every other application stays usable, and asks for picks
/// of its own beside it.
#[must_use]
pub fn seat_held<S: DirectorySource, F: PickSources<S>>(
    lock: &ScreenLock,
    (picker, focused): (&SessionPicker<S, F>, Option<WindowId>),
    prompts: (&ConfirmPrompt, &AuthorisePrompt, &ResolutionPrompt),
) -> bool {
    seat_modal(lock, prompts) || picker.holds_keyboard(focused)
}

/// Whether a surface the session draws for a trusted decision is on screen:
/// the screen lock, any pick, or a system-modal prompt.
///
/// Wider than [`seat_held`]: a picker the user has left still shows a file
/// choice, so nothing that may draw over windows or watch the pointer — the
/// desktop layer surface — may stand over it while any pick is open.
#[must_use]
pub fn trusted_up<S: DirectorySource, F: PickSources<S>>(
    lock: &ScreenLock,
    picker: &SessionPicker<S, F>,
    prompts: (&ConfirmPrompt, &AuthorisePrompt, &ResolutionPrompt),
) -> bool {
    seat_modal(lock, prompts) || picker.is_open()
}

/// Where a window's own menu opens against the press `anchor` its application
/// reported.
///
/// Trailing with no clearance is what makes the press point a *corner* of the
/// plate rather than a point inside it, and edge-adjacency is what a chain
/// needs so travelling from a parent row into its own child crosses only the
/// parent's rim. Named here because two independent readers need the same values:
/// the session, which places the chain, and the QEMU vertical, which
/// reconstructs where a row was drawn in order to click it.
#[must_use]
pub const fn window_menu_placement(anchor: Rect) -> PlatePlacement {
    PlatePlacement::adjacent(anchor)
}

/// The scale, theme and screen every menu-chain geometry answer resolves at.
///
/// Taken from the session and the compositor rather than a copy of its own, so
/// a chain is placed at exactly the density and theme the desktop is drawn at —
/// the *floating* theme, since a plate is desktop chrome over a blurred
/// backdrop like the bar and its popups. One definition, so the pixels a plate
/// is painted with and the row rectangles it is hit-tested against can never
/// come from two themes.
///
/// It takes the session rather than the whole shell so the caller can hold the
/// chain, or the shell's own window records, mutably while it reads these.
#[must_use]
pub fn chain_geometry<'a>(
    session: &'a DesktopSession,
    compositor: &Compositor,
) -> ChainGeometry<'a> {
    ChainGeometry {
        screen: compositor.screen_rect(),
        scale: compositor.scale(),
        theme: session.floating_theme(),
        epoch: compositor.chrome_epoch(),
    }
}

impl ShellWindowHost<'_> {
    /// The picture a host hands over as `picture`, `pixels` its rows with
    /// nothing between them, through the one decode every client's pixels go
    /// through: premultiplied whatever the host wrote.
    fn hosted_picture(&self, picture: &HostedPicture, pixels: &[u8]) -> Result<Surface, Errno> {
        let mut surface =
            Surface::new(picture.width_px, picture.height_px).ok_or(Errno::OutOfMemory)?;
        let mode = DisplayMode {
            width_px: picture.width_px,
            height_px: picture.height_px,
            stride_bytes: picture
                .width_px
                .saturating_mul(picture.format.bytes_per_pixel()),
            format: picture.format,
        };
        let whole = DamageRect {
            x: 0,
            y: 0,
            width_px: picture.width_px,
            height_px: picture.height_px,
        };
        let runner = self.compositor.job_runner();
        winframe::decode(pixels, &mut surface, &mode, whole, runner)?;
        Ok(surface)
    }

    /// Window `window_id`'s client put at screen point `wanted`, or as near as
    /// the user could drag it, its owner told how far from there that is.
    fn put_client(&mut self, window_id: u64, wm: WindowId, wanted: Point) -> Result<(), Errno> {
        let client = self
            .compositor
            .window_client_rect(wm)
            .ok_or(Errno::NotFound)?
            .origin;
        let outer = self
            .compositor
            .window(wm)
            .map(Window::origin)
            .ok_or(Errno::NotFound)?;
        let asked = Point::new(
            wanted.x.saturating_sub(client.x.saturating_sub(outer.x)),
            wanted.y.saturating_sub(client.y.saturating_sub(outer.y)),
        );
        let origin = tairix_wm::reachable_origin(wm, asked, self.compositor);
        self.compositor.move_window(wm, origin);
        self.windows
            .moved_by_owner(window_id, wanted, self.compositor);
        Ok(())
    }
}

impl tairix_window::WindowHost for ShellWindowHost<'_> {
    fn window_opened(
        &mut self,
        owner: ProcId,
        window_id: u64,
        surface: &DisplayMode,
        title: &str,
        sizing: WindowSizing,
    ) -> Result<(), Errno> {
        let origin = self.windows.next_origin();
        // Opened off screen: the pixels are the application's, so there is
        // nothing to show until it presents. The window is listed on the bar
        // from here on, and `window_presented` maps it.
        let Some(wm) = self.shell.open_unpresented_window(
            self.compositor,
            origin,
            (surface.width_px, surface.height_px),
            title,
        ) else {
            return Err(Errno::LengthOutOfRange);
        };
        // A served application window is decorated by the window manager: the
        // title bar (with the Close / Minimize / PutToBack / SizeToggle
        // controls) and the frame rim are composed around the app's content.
        // The app never draws its own chrome; it reacts to the typed lifecycle
        // events the controls raise over the window path. The app's own
        // sizing choice decides whether a live size toggle and the invisible
        // resize edges — which overlap the client's outer pixels rather than
        // reserving a visible band — are offered.
        self.shell
            .decorate_window(self.compositor, wm, title, sizing.resizable());
        // The range of clients the app said it can lay out bounds what a
        // *user* may drag the window to, so a drag never squeezes the app past
        // the point where it resizes itself back and the two fight, and never
        // grows a window past the size its content stops filling. The window
        // manager still enforces its own furniture floor over the top.
        self.compositor.set_window_client_size_range(
            wm,
            (sizing.min_width_px(), sizing.min_height_px()),
            (sizing.max_width_px(), sizing.max_height_px()),
        );
        // Placed once the decoration band is on and the outer rectangle is
        // therefore known, so the clamp measures the real window rather than
        // re-deriving the frame's insets. A slot that already fits moves
        // nothing and costs no damage.
        if let Some(bounds) = self.compositor.window(wm).map(Window::bounds) {
            let placed = placed_outer(
                self.windows.opened,
                (bounds.width, bounds.height),
                self.shell.work_area(self.compositor),
            );
            self.compositor.move_window(wm, placed.origin);
        }
        self.windows.opened += 1;
        self.windows.insert(
            window_id,
            wm,
            Standing::TopLevel,
            owner,
            FirstFrame::Unpresented,
        );
        // Who owns this window is the kernel's answer, kept for the
        // identification pass that runs once this request is served.
        self.windows.opened_owners.push((wm, owner));
        Ok(())
    }

    fn layer_opened(
        &mut self,
        owner: ProcId,
        window_id: u64,
        surface: &DisplayMode,
        x: i32,
        y: i32,
        depth: LayerDepth,
    ) -> Result<(), Errno> {
        // The wire bound is the ceiling at a UI scale of one; this is the
        // same bound in the pixels the desktop is actually drawn in, so a
        // surface cannot grow past it by asking on a dense screen.
        if !fits_layer_bound(
            (surface.width_px, surface.height_px),
            self.compositor.scale(),
        ) {
            self.windows
                .layers
                .note(LayerDecision::Refused(Errno::LengthOutOfRange));
            return Err(Errno::LengthOutOfRange);
        }
        let work_area = self.shell.work_area(self.compositor);
        if work_area.is_empty() {
            self.windows
                .layers
                .note(LayerDecision::Refused(Errno::NotFound));
            return Err(Errno::NotFound);
        }
        if !self.windows.layers.has_room() {
            self.windows
                .layers
                .note(LayerDecision::Refused(Errno::LimitExceeded));
            return Err(Errno::LimitExceeded);
        }
        let origin = clamped_origin((x, y), (surface.width_px, surface.height_px), work_area);
        // Opened *transparent* rather than unpresented, and off the taskbar.
        // A window opened unpresented stays hidden until something maps it,
        // and the only mapping path is the taskbar's — which a companion is
        // deliberately not on, so it would never have become visible at all.
        // A transparent surface is in the stack from the start, which the
        // stacking and terrain paths want anyway, and its shaped hit test
        // catches nothing until the client has drawn into it.
        let Some(blank) = Surface::new(surface.width_px, surface.height_px) else {
            self.windows
                .layers
                .note(LayerDecision::Refused(Errno::OutOfMemory));
            return Err(Errno::OutOfMemory);
        };
        let wm = self.compositor.add_window(origin, blank);
        self.compositor.set_app_presented(wm, true);
        apply_participation(
            self.compositor,
            wm,
            self.shell.presenter().bar_window(),
            depth,
        );
        // A surface opened while a trusted surface is up stays hidden until
        // that surface goes, rather than appearing over it.
        if self.windows.layers.is_suppressed() {
            self.compositor.set_visible(wm, false);
        }
        if let Err(err) = self
            .windows
            .layers
            .opened(LayerSurface { ipc: window_id, wm })
        {
            self.compositor.remove(wm);
            self.windows.layers.note(LayerDecision::Refused(err));
            return Err(err);
        }
        self.windows.layers.note(LayerDecision::Opened);
        self.windows
            .insert(window_id, wm, Standing::Layer, owner, FirstFrame::Awaited);
        Ok(())
    }

    fn layer_refused(&mut self, owner: ProcId, reason: Errno) {
        let _ = owner;
        self.windows.layers.note(LayerDecision::Refused(reason));
    }

    fn layer_placed(
        &mut self,
        window_id: u64,
        x: i32,
        y: i32,
        depth: LayerDepth,
    ) -> Result<(), Errno> {
        let Some(wm) = self.windows.wm_id(window_id) else {
            return Err(Errno::NotFound);
        };
        let Some(bounds) = self.compositor.window(wm).map(Window::bounds) else {
            return Err(Errno::NotFound);
        };
        let work_area = self.shell.work_area(self.compositor);
        if work_area.is_empty() {
            return Err(Errno::NotFound);
        }
        let origin = clamped_origin((x, y), (bounds.width, bounds.height), work_area);
        self.compositor.move_window(wm, origin);
        stack_at_depth(
            self.compositor,
            wm,
            self.shell.presenter().bar_window(),
            depth,
        );
        Ok(())
    }

    fn window_move_requested(&mut self, window_id: u64, dx: i32, dy: i32) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        // A window the user is moving or resizing, or one filling the
        // screen, stays as the user has it.
        let grabbed = self.shell.router().wm().grabbed() == Some(wm);
        if grabbed {
            self.windows.grab_told = Some(window_id);
        }
        if grabbed || self.seat_held || self.shell.drag_active() || self.windows.is_held(window_id)
        {
            return Err(Errno::SeatBusy);
        }
        let window = self.compositor.window(wm).ok_or(Errno::NotFound)?;
        if window.size_state() != WindowSizeState::Restored {
            return Err(Errno::Busy);
        }
        let client = self
            .compositor
            .window_client_rect(wm)
            .ok_or(Errno::NotFound)?
            .origin;
        let wanted = Point::new(client.x.saturating_add(dx), client.y.saturating_add(dy));
        self.put_client(window_id, wm, wanted)
    }

    fn window_place_requested(&mut self, window_id: u64, x: i32, y: i32) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        if !self.windows.is_unpresented(window_id) {
            return Err(Errno::Busy);
        }
        let work_area = self.shell.work_area(self.compositor);
        self.put_client(window_id, wm, on_work_area(work_area, Point::new(x, y)))
    }

    fn foreign_desktop_admitted(
        &mut self,
        owner: ProcId,
        app: Option<&AttestedApp>,
        asked: HostedAsk,
    ) -> Result<(), Errno> {
        if app.is_some_and(|app| self.manifests.hosts_foreign_desktop(app)) {
            return Ok(());
        }
        let event = match asked {
            HostedAsk::Placement => (PLACEMENT_REFUSED, PLACEMENT_REFUSED_MESSAGE),
            HostedAsk::AttachedWindow => (ATTACHED_REFUSED, ATTACHED_REFUSED_MESSAGE),
            HostedAsk::Slot => (HOSTED_SLOT_REFUSED, HOSTED_SLOT_REFUSED_MESSAGE),
            HostedAsk::Menu => (HOSTED_MENU_REFUSED, HOSTED_MENU_REFUSED_MESSAGE),
            HostedAsk::Drag => (HOSTED_DRAG_REFUSED, HOSTED_DRAG_REFUSED_MESSAGE),
        };
        self.note_window_refused(
            event,
            (Some(owner), 0),
            "its manifest does not declare it hosts a foreign desktop",
        );
        Err(Errno::PermissionDenied)
    }

    fn attached_opened(
        &mut self,
        owner: ProcId,
        window_id: u64,
        spec: &AttachedSpec,
    ) -> Result<(), Errno> {
        let offset = Point::new(spec.offset_x, spec.offset_y);
        let blank = |fill| {
            Surface::filled(spec.surface.width_px, spec.surface.height_px, fill)
                .ok_or(Errno::OutOfMemory)
        };
        let (wm, standing) = match spec.on {
            AttachedOn::Window(parent) => {
                let parent = self.windows.wm_id(parent).ok_or(Errno::NotFound)?;
                let content = blank(OPEN_FILL.premultiply())?;
                let wm = self
                    .shell
                    .open_attached_window(self.compositor, parent, offset, content, spec.framed)
                    .ok_or(Errno::NotSupported)?;
                (wm, Standing::Attached(parent))
            }
            AttachedOn::Desktop => {
                let work_area = self.shell.work_area(self.compositor);
                let content = blank(Pixel::TRANSPARENT)?;
                let wm = self
                    .compositor
                    .add_window(on_work_area(work_area, offset), content);
                // As a layer surface beneath the windows stands, whose
                // wallpaper it shows round what it draws.
                apply_participation(self.compositor, wm, None, LayerDepth::Below);
                let standing = Standing::OnDesktop {
                    at: offset,
                    next: offset,
                };
                (wm, standing)
            }
        };
        self.compositor.set_app_presented(wm, true);
        self.windows
            .insert(window_id, wm, standing, owner, FirstFrame::Awaited);
        Ok(())
    }

    fn attached_placed(
        &mut self,
        window_id: u64,
        offset_x: i32,
        offset_y: i32,
    ) -> Result<(), Errno> {
        let offset = Point::new(offset_x, offset_y);
        let record = self.windows.records.get_mut(&window_id);
        let record = record.ok_or(Errno::NotFound)?;
        if let Standing::OnDesktop { ref mut next, .. } = record.standing {
            *next = offset;
            return Ok(());
        }
        if self.compositor.place_attached(record.wm, offset) {
            Ok(())
        } else {
            Err(Errno::NotSupported)
        }
    }

    fn scroll_bars_declared(&mut self, window_id: u64, bars: &ScrollBars) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        let reframed = self.compositor.declare_scroll_bars(wm, bars);
        self.owe_reframed(wm, reframed)
    }

    fn furniture_declared(
        &mut self,
        window_id: u64,
        furniture: WindowFurniture,
    ) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        let reframed = self.compositor.declare_furniture(wm, furniture);
        self.owe_reframed(wm, reframed)
    }

    fn window_restack_requested(
        &mut self,
        window_id: u64,
        anchor: u64,
        place: StackPlace,
    ) -> Result<(), Errno> {
        if self.seat_held
            || self.shell.drag_active()
            || self.windows.is_held(window_id)
            || self.windows.is_held(anchor)
        {
            return Err(Errno::SeatBusy);
        }
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        let anchor_wm = self.windows.wm_id(anchor).ok_or(Errno::NotFound)?;
        let owner = self.windows.owner_of(window_id).ok_or(Errno::NotFound)?;
        let windows = &*self.windows;
        let own = |over: WindowId| {
            windows.ipc_id(over).and_then(|over| windows.owner_of(over)) == Some(owner)
        };
        let over_others = !self
            .compositor
            .lifted_over(wm, anchor_wm, place)
            .ok_or(Errno::NotFound)?
            .all(own);
        // Bringing a window over another application's is the desktop's
        // decision, never the application's.
        if over_others {
            self.note_window_refused(
                (RESTACK_REFUSED, RESTACK_REFUSED_MESSAGE),
                (Some(owner), window_id),
                "over another application's window",
            );
            return Err(Errno::PermissionDenied);
        }
        if !self.compositor.stack_against(wm, anchor_wm, place) {
            return Err(Errno::NotFound);
        }
        Ok(())
    }

    fn layer_terrain(&mut self, window_id: u64, out: &mut [TerrainPlate]) -> Result<usize, Errno> {
        let Some(wm) = self.windows.wm_id(window_id) else {
            return Err(Errno::NotFound);
        };
        Ok(terrain_into(self.compositor, wm, out))
    }

    fn popup_opened(
        &mut self,
        window_id: u64,
        parent_window_id: u64,
        offset_x: i32,
        offset_y: i32,
        surface: &DisplayMode,
    ) -> Result<(), Errno> {
        // A popup takes the keyboard as it opens, so none opens while a lock,
        // the picker or a prompt holds the seat, nor for a held window.
        if self.seat_held || self.windows.is_held(parent_window_id) {
            return Err(Errno::SeatBusy);
        }
        // An app is never told where its own window sits, so the offset it
        // asked for is relative to its parent's client origin and the
        // absolute point is the session's to resolve. A parent the session
        // has no window for refuses the popup rather than placing it
        // somewhere invented.
        let Some(parent) = self.windows.wm_id(parent_window_id) else {
            return Err(Errno::NotFound);
        };
        let Some(owner) = self.windows.owner_of(parent_window_id) else {
            return Err(Errno::NotFound);
        };
        let Some(client) = self.compositor.window_client_rect(parent) else {
            return Err(Errno::NotFound);
        };
        let Some(content) =
            Surface::filled(surface.width_px, surface.height_px, OPEN_FILL.premultiply())
        else {
            return Err(Errno::OutOfMemory);
        };
        let placed = Rect::new(
            client.left().saturating_add(offset_x),
            client.top().saturating_add(offset_y),
            surface.width_px,
            surface.height_px,
        )
        .clamped_onto(self.compositor.screen_rect());
        // Undecorated on purpose: a popup is a transient its parent owns, so
        // it wears no title bar, no controls, and no taskbar entry, and the
        // app that opened it is what dismisses it. The window manager stacks
        // it on its parent from here on.
        let Some(wm) =
            self.shell
                .open_popup_window(self.compositor, parent, placed.origin, content)
        else {
            return Err(Errno::NotFound);
        };
        self.compositor.set_app_presented(wm, true);
        self.windows.insert(
            window_id,
            wm,
            Standing::Popup(parent),
            owner,
            FirstFrame::Awaited,
        );
        Ok(())
    }

    fn tool_opened(&mut self, window_id: u64, spec: &ToolSpec) -> Result<(), Errno> {
        // Opening one restacks its family to the front, which must never put
        // an application's window over a lock, the picker or a prompt, nor
        // give a held window a way past its holder.
        if self.seat_held || self.windows.is_held(spec.transient.parent_window_id) {
            return Err(Errno::SeatBusy);
        }
        let transient = &spec.transient;
        let Some(parent) = self.windows.wm_id(transient.parent_window_id) else {
            return Err(Errno::NotFound);
        };
        let Some(owner) = self.windows.owner_of(transient.parent_window_id) else {
            return Err(Errno::NotFound);
        };
        let Some(client) = self.compositor.window_client_rect(parent) else {
            return Err(Errno::NotFound);
        };
        let (width, height) = (transient.surface.width_px, transient.surface.height_px);
        let Some(content) = Surface::filled(width, height, OPEN_FILL.premultiply()) else {
            return Err(Errno::OutOfMemory);
        };
        // As for a popup, the offset is from the parent's client origin, the
        // one place an application can name without being told the screen.
        let at = Point::new(
            client.left().saturating_add(spec.offset_x),
            client.top().saturating_add(spec.offset_y),
        );
        let Some(wm) = self.shell.open_tool_window(
            self.compositor,
            parent,
            at,
            content,
            spec.title.as_str(),
            spec.sizing.resizable(),
        ) else {
            return Err(Errno::NotFound);
        };
        self.compositor.set_app_presented(wm, true);
        // As a window's, the range of clients its application can lay out
        // bounds what the user may drag it to.
        self.compositor.set_window_client_size_range(
            wm,
            (spec.sizing.min_width_px(), spec.sizing.min_height_px()),
            (spec.sizing.max_width_px(), spec.sizing.max_height_px()),
        );
        // A press the parent no longer holds carries nothing: the window
        // stays where the offset put it.
        if let Some(along) = spec.carry {
            let _ = self
                .shell
                .carry_tool_window(self.compositor, parent, wm, along);
        }
        self.windows.insert(
            window_id,
            wm,
            Standing::Tool(parent),
            owner,
            FirstFrame::Awaited,
        );
        Ok(())
    }

    fn dialog_opened(
        &mut self,
        window_id: u64,
        focus: bool,
        spec: &DialogSpec,
    ) -> Result<(), Errno> {
        let owner_id = spec.transient.parent_window_id;
        let Some(over) = self.windows.wm_id(owner_id) else {
            return Err(Errno::NotFound);
        };
        let Some(owner) = self.windows.owner_of(owner_id) else {
            return Err(Errno::NotFound);
        };
        // The attested name comes first, so a long title elides itself rather
        // than the name, and no dialog reads as the desktop's own prompt.
        let title = self.titled_by(owner, |speaker| dialog_title(speaker, spec.title.as_str()));
        let asked = (
            spec.transient.surface.width_px,
            spec.transient.surface.height_px,
        );
        let (width, height) = self.dialog_extent(asked);
        let Some(content) = Surface::filled(width, height, OPEN_FILL.premultiply()) else {
            return Err(Errno::OutOfMemory);
        };
        let modal = spec.modality == DialogModality::OwnerModal;
        let Some(wm) = self.shell.open_dialog_window(
            self.compositor,
            over,
            content,
            &title,
            (modal, focus, self.seat_held),
        ) else {
            return Err(Errno::NotFound);
        };
        self.compositor.set_app_presented(wm, true);
        if modal {
            self.windows.holds.take(over, wm);
        }
        self.windows.insert(
            window_id,
            wm,
            Standing::Dialog(over),
            owner,
            FirstFrame::Awaited,
        );
        // Larger than the screen holds, it is fitted to it and told so; its
        // content then scrolls inside it.
        if (width, height) != asked {
            self.windows.owed.push_back(WindowEvent::Resized {
                window_id,
                width_px: width,
                height_px: height,
                state: WindowSizeState::Restored,
            });
        }
        Ok(())
    }

    fn window_resized(
        &mut self,
        window_id: u64,
        surface: &DisplayMode,
        view: Option<&WindowView>,
    ) -> Result<(), Errno> {
        // The engine has validated and re-mapped the frames; the window's
        // frame follows, so its furniture agrees with what the app now draws.
        let Some(&WindowRecord { wm, standing, .. }) = self.windows.records.get(&window_id) else {
            return Err(Errno::NotFound);
        };
        // A drag owns the geometry until its grab ends, so adopting the app's
        // size would fight it once per sample.
        if self.shell.router().wm().resizing() == Some(wm) {
            return self.window_reframed(window_id, view);
        }
        let asked = (surface.width_px, surface.height_px);
        // No larger than it could have been opened.
        if matches!(standing, Standing::Layer) && !fits_layer_bound(asked, self.compositor.scale())
        {
            self.windows
                .layers
                .note(LayerDecision::Refused(Errno::LengthOutOfRange));
            return Err(Errno::LengthOutOfRange);
        }
        // A dialog grown past the screen is fitted to it as it was on opening,
        // told so, and kept within the work area.
        let (width, height) = match standing {
            Standing::Dialog(_) => self.dialog_extent(asked),
            Standing::TopLevel
            | Standing::Popup(_)
            | Standing::Tool(_)
            | Standing::Attached(_)
            | Standing::Layer
            | Standing::OnDesktop { .. } => asked,
        };
        let held = self.compositor.window(wm).map(Window::client_size);
        if !self.compositor.resize_window_client(wm, width, height) {
            // An empty client size, or a window the compositor no longer
            // knows: refuse the resize (fail closed).
            return Err(Errno::LengthOutOfRange);
        }
        // A picture the compositor cannot hold refuses the resize, so the
        // geometry it had is put back.
        if let Err(errno) = self.compositor.set_window_view(wm, view.copied()) {
            if let Some((width, height)) = held {
                let _ = self.compositor.resize_window_client(wm, width, height);
            }
            return Err(errno);
        }
        if let Some(bounds) = self.compositor.window(wm).map(Window::bounds) {
            self.menu
                .lent_resized(window_id, (bounds.width, bounds.height));
        }
        if let Standing::Dialog(_) = standing {
            let area = self.shell.work_area(self.compositor);
            if let Some(bounds) = self.compositor.window(wm).map(Window::bounds) {
                let _ = self
                    .compositor
                    .move_window(wm, bounds.clamped_onto(area).origin);
            }
            if (width, height) != asked {
                self.windows.owed.push_back(WindowEvent::Resized {
                    window_id,
                    width_px: width,
                    height_px: height,
                    state: WindowSizeState::Restored,
                });
            }
        }
        Ok(())
    }

    fn window_reframed(&mut self, window_id: u64, view: Option<&WindowView>) -> Result<(), Errno> {
        // The view changes all the same: it shapes the pixels the app is about
        // to present.
        let record = self.windows.records.get(&window_id);
        let wm = record.ok_or(Errno::NotFound)?.wm;
        self.compositor.set_window_view(wm, view.copied())
    }

    fn window_retitled(&mut self, window_id: u64, title: &str) -> Result<(), Errno> {
        // The engine attested the caller and validated that the window is
        // its own, and bounded the title on decode. One shell call moves
        // the title bar and the taskbar entry together, so the two can
        // never name different subjects. A popup carries neither, and a
        // window the session no longer knows fails closed.
        let Some(&WindowRecord {
            wm,
            standing,
            owner,
            ..
        }) = self.windows.records.get(&window_id)
        else {
            return Err(Errno::NotFound);
        };
        // A tool window's band is its only label: it has no taskbar entry. A
        // dialog's goes on naming its application first.
        let retitled = match standing {
            Standing::Tool(_) => self.compositor.set_window_title(wm, title),
            Standing::Dialog(_) => {
                let named = self.titled_by(owner, |speaker| dialog_title(speaker, title));
                self.compositor.set_window_title(wm, &named)
            }
            Standing::TopLevel | Standing::Popup(_) | Standing::Layer => {
                self.shell.retitle_window(self.compositor, wm, title)
            }
            // Neither has a band to read one or an entry to list.
            Standing::Attached(_) | Standing::OnDesktop { .. } => return Err(Errno::NotSupported),
        };
        if !retitled {
            return Err(Errno::NotFound);
        }
        // A window not yet on screen shows its title with its first frame,
        // which is already announced.
        if let Some(record) = self.windows.records.get_mut(&window_id) {
            record.retitled |= record.first_frame == FirstFrame::Shown;
        }
        Ok(())
    }

    fn window_sizing_changed(&mut self, window_id: u64, sizing: WindowSizing) -> Result<(), Errno> {
        // The engine attested the caller, validated that the window is its
        // own, and refused a range naming no reachable size. What is left to
        // check is the one thing only the session can see: whether the
        // sizing agrees with the furniture the window was decorated with.
        // Resizability decides whether there is a grabber and a live size
        // toggle at all, so a window cannot change kind under a range
        // restatement — it fails closed instead of ending up decorated one
        // way and bounded the other.
        let Some(record) = self.windows.records.get(&window_id) else {
            return Err(Errno::NotFound);
        };
        let wm = record.wm;
        // The *declaration*, not the furniture currently drawn: a
        // fullscreen window restating its range means the range it is held
        // to when it returns.
        let decorated_resizable = self
            .compositor
            .window_declared_resizable(wm)
            .unwrap_or(false);
        if decorated_resizable != sizing.resizable() {
            return Err(Errno::NotSupported);
        }
        if !self.compositor.set_window_client_size_range(
            wm,
            (sizing.min_width_px(), sizing.min_height_px()),
            (sizing.max_width_px(), sizing.max_height_px()),
        ) {
            return Err(Errno::NotFound);
        }
        // A window being dragged is held to the new range from where the
        // pointer rests, at once; any other is held to it where it stands.
        if self.shell.router().wm().resizing() == Some(wm) {
            let ended = match self.shell.restate_resize(self.compositor) {
                InputResponse::Resized { .. } => false,
                InputResponse::ResizeEnded { .. } => true,
                _ => return Ok(()),
            };
            if let Some(event) =
                resize_drag_event(wm, ended, self.shell, self.compositor, self.windows)
            {
                self.windows.owed.push_back(event);
            }
            return Ok(());
        }
        let work_area = self.shell.work_area(self.compositor);
        if let Some((state, client)) = self.compositor.hold_window_in_size_range(wm, work_area) {
            self.windows.owed.push_back(WindowEvent::Resized {
                window_id,
                width_px: client.width,
                height_px: client.height,
                state,
            });
        }
        Ok(())
    }

    fn window_size_state_changed(
        &mut self,
        window_id: u64,
        state: WindowSizeState,
    ) -> Result<(), Errno> {
        // The engine attested the caller and validated ownership; the
        // geometry is the window manager's, so it decides and reports what
        // it actually applied. A window it will not move is refused rather
        // than half-applied.
        let Some(record) = self.windows.records.get(&window_id) else {
            return Err(Errno::NotFound);
        };
        let wm = record.wm;
        let work_area = self.shell.work_area(self.compositor);
        let Some((applied, client)) = self.compositor.set_window_size_state(wm, state, work_area)
        else {
            return Err(Errno::NotSupported);
        };
        self.windows
            .note_sized(window_id, applied, (client.width, client.height));
        self.windows.owed.push_back(WindowEvent::Resized {
            window_id,
            width_px: client.width,
            height_px: client.height,
            state: applied,
        });
        Ok(())
    }

    fn tooltip_declared(
        &mut self,
        window_id: u64,
        region: WindowRegion,
        text: &str,
    ) -> Result<(), Errno> {
        // The window is the caller's own — the engine resolved ownership from
        // the attested caller before this — so the seat holds what it says
        // about it and the dwell decides when to show it. Resolved to the
        // compositor window here, where the map is at hand, so placing the
        // plate later needs only the screen.
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        self.shell
            .declare_tooltip(TipSource::Window(wm), region, text, self.compositor);
        Ok(())
    }

    fn clipboard_set(
        &mut self,
        window_id: u64,
        region: ClientRegion,
        len: u64,
        kind: ClipboardKind,
    ) -> Result<(), Errno> {
        self.require_user(window_id)?;
        self.clipboard.put(region, len, kind)
    }

    fn clipboard_get(
        &mut self,
        window_id: u64,
        region: ClientRegion,
    ) -> Result<ClipboardHeld, Errno> {
        self.require_user(window_id)?;
        self.clipboard.get(region)
    }

    fn cursor_set(&mut self, window_id: u64, shape: CursorShape) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        let hint = match shape {
            CursorShape::Arrow => CursorHint::Shape(CursorKind::Arrow),
            CursorShape::Text => CursorHint::Shape(CursorKind::Text),
            CursorShape::Pointer => CursorHint::Shape(CursorKind::Pointer),
            CursorShape::Busy => CursorHint::Shape(CursorKind::Busy),
            CursorShape::Crosshair => CursorHint::Shape(CursorKind::Crosshair),
            CursorShape::None => CursorHint::Hidden,
        };
        if !self.compositor.set_window_cursor(wm, hint) {
            return Err(Errno::NotFound);
        }
        // A shape asked for while the pointer rests on the window shows now,
        // not at the next pointer motion.
        self.shell.refresh_cursor(self.compositor);
        Ok(())
    }

    fn keyboard_mode_set(&mut self, window_id: u64, mode: KeyboardMode) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        if !self.compositor.set_window_keyboard(wm, mode) {
            return Err(Errno::NotFound);
        }
        Ok(())
    }

    fn pointer_lock_set(&mut self, window_id: u64, locked: bool) -> Result<(), Errno> {
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        if !locked {
            if self.shell.pointer_lock() == Some(wm) {
                let _ = self.shell.unlock_pointer(self.compositor);
            }
            return Ok(());
        }
        // A surface of the desktop's that holds the seat holds its pointer.
        if self.seat_held || self.menu.is_open() {
            return Err(Errno::PermissionDenied);
        }
        self.shell.lock_pointer(wm, self.compositor)
    }

    fn frames_dropped(&mut self, window_id: u64, serial: u64) {
        self.windows.frames_unseen(window_id, serial);
    }

    fn window_closed(&mut self, window_id: u64) {
        self.windows.closed.push(window_id);
        self.apps.window_gone(window_id);
        // Nothing a dead window declared can still be true.
        if let Some(wm) = self.windows.wm_id(window_id) {
            self.shell.forget_tooltip(TipSource::Window(wm));
            if self.shell.pointer_lock() == Some(wm) {
                let _ = self.shell.unlock_pointer(self.compositor);
            }
        }
        // A chain is scoped by the window that asked for it, so the window
        // going means the chain goes; its answer is queued for the session's
        // one delivery point.
        self.menu.dismiss_owner(window_id);
        self.menu.window_gone(window_id);
        // A window that dies mid-pick takes its picker down with it: the
        // engine already dropped the pending pick with the record, so no
        // conclusion is (or could be) delivered.
        self.picker
            .abort_for(window_id, self.shell, self.compositor);
        // So does a drag it began, with no one left to tell, and a save for
        // it; a window another save was offered to hears the offer end once
        // the engine lets go.
        if let Some(end) = self.shell.abort_drag_for(self.compositor, window_id) {
            self.windows.owed.push_back(end);
        }
        // Retiring a layer surface is an ordinary close, so the feeds stop
        // here rather than needing a teardown path of their own.
        let _ = self.windows.layers.closed(window_id);
        if let Some(record) = self.windows.take(window_id) {
            // A dialog holding the keyboard hands it to the front of its
            // owner: the holder behind it, else the owner.
            let holds = &mut self.windows.holds;
            let next = match record.standing {
                Standing::Dialog(owner) => holds.release(record.wm).or(Some(holds.front(owner))),
                Standing::TopLevel
                | Standing::Popup(_)
                | Standing::Tool(_)
                | Standing::Attached(_)
                | Standing::Layer
                | Standing::OnDesktop { .. } => None,
            };
            holds.forget(record.wm);
            self.windows
                .pick_holds
                .retain(|_, hold| hold.held != record.wm);
            // Only a window of its own was ever a task, so the others leave
            // through the taskbar-less path; the engine tears a parent's
            // transients down with it, so each arrives here in its own turn.
            let _ = if record.standing == Standing::TopLevel {
                self.shell.close_window(self.compositor, record.wm)
            } else {
                self.shell
                    .close_transient_window(self.compositor, record.wm, next)
            };
            self.note_window(
                (WINDOW_CLOSED, WINDOW_CLOSED_MESSAGE),
                (Some(record.owner), window_id),
            );
        }
    }

    fn menu_open_requested(
        &mut self,
        client: ProcId,
        anchor: MenuAnchor,
        open_id: u64,
        menu: &AppMenu,
    ) -> Result<(), Errno> {
        let owner = ChainOwner::App {
            client,
            owner: anchor.owner(),
            open_id,
            revision: MENU_OPEN_REVISION,
        };
        let (placement, held) = match anchor {
            MenuAnchor::Window { window_id, region } => {
                // An application is never told where its window sits, so the
                // anchor it states is window-local and resolving it against the
                // live client origin is the session's job. A window the session
                // cannot place refuses the chain rather than anchoring it
                // somewhere invented.
                let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
                let rect = self
                    .compositor
                    .window_client_rect(wm)
                    .ok_or(Errno::NotFound)?;
                let anchor = Rect::new(
                    rect.left().saturating_add(region.x()),
                    rect.top().saturating_add(region.y()),
                    region.width_px(),
                    region.height_px(),
                );
                (window_menu_placement(anchor), self.seat_refusal(window_id))
            }
            MenuAnchor::Slot { slot_id } => {
                let scale = self.compositor.scale();
                let placement = self
                    .shell
                    .session()
                    .taskbar()
                    .hosted_menu_placement((client, slot_id), scale)
                    .ok_or(Errno::NotFound)?;
                let held = seat_menu_refusal(
                    self.compositor.screen_rect(),
                    self.seat_held || self.shell.drag_active(),
                );
                (placement, held)
            }
        };
        // A seat condition is not a bad request: the open is accepted, so the
        // application is owed its one answer, and it gets the reason instead
        // of a chain. Refusing the call would spend no id and leave the
        // application unable to tell "the desktop cannot" from "I asked
        // wrongly".
        if let Some(reason) = held {
            self.menu.refuse(owner, reason);
            return Ok(());
        }
        let model = self.app_menu_model(client, anchor.owner(), menu)?;
        let geom = chain_geometry(self.shell.session(), self.compositor);
        self.menu
            .open(owner, model, placement, &geom)
            .map_err(|ModelRefused::NoRows| Errno::OutOfRange)
    }

    fn menu_restate_requested(
        &mut self,
        client: ProcId,
        owner: MenuOwner,
        (open_id, revision): (u64, u32),
        menu: &AppMenu,
    ) -> Result<(), Errno> {
        let to = ChainOwner::App {
            client,
            owner,
            open_id,
            revision,
        };
        let shown = match self.menu.owner() {
            Some(shown) if menu::same_open(shown, &to) => shown.clone(),
            // A chain no longer up has its answer on the way, so asking to
            // restate it is no fault of the application's.
            _ => return Ok(()),
        };
        let model = self.app_menu_model(client, owner, menu)?;
        let geom = chain_geometry(self.shell.session(), self.compositor);
        self.menu
            .restate(&shown, to, model, &geom)
            .map(|_| ())
            .map_err(|ModelRefused::NoRows| Errno::OutOfRange)
    }

    fn menu_child_given(
        &mut self,
        client: ProcId,
        owner: MenuOwner,
        (open_id, item): (u64, AppMenuItemId),
        child: &MenuChild,
    ) -> Result<(), Errno> {
        let asked = ChainOwner::App {
            client,
            owner,
            open_id,
            revision: MENU_OPEN_REVISION,
        };
        let geom = chain_geometry(self.shell.session(), self.compositor);
        let given = match *child {
            MenuChild::Rows(ref rows) => {
                let rows = ChainModel::from_app_menu(rows.title(), rows, None);
                self.menu.give_rows(&asked, item, &rows, &geom)
            }
            MenuChild::Window(window_id) => {
                let size = self.lendable(owner, window_id).ok_or(Errno::NotFound)?;
                self.menu
                    .give_window(&asked, item, (window_id, size), &geom)
            }
        };
        given.map_err(|refused| match refused {
            GiftRefused::NotWanted => Errno::NotFound,
            GiftRefused::Unshowable | GiftRefused::Ambiguous => Errno::OutOfRange,
        })
    }

    fn menu_end_requested(
        &mut self,
        client: ProcId,
        owner: MenuOwner,
        open_id: u64,
    ) -> Result<(), Errno> {
        let asked = ChainOwner::App {
            client,
            owner,
            open_id,
            revision: MENU_OPEN_REVISION,
        };
        self.menu.end(&asked);
        Ok(())
    }

    fn alert_opened(&mut self, open: &AlertOpen<'_>) -> Result<(), Errno> {
        let title = self.titled_by(open.owner, |speaker| {
            alert_title(open.spec.severity(), speaker)
        });
        let owner = match open.window {
            Some(window_id) => Some(self.windows.wm_id(window_id).ok_or(Errno::NotFound)?),
            None => None,
        };
        let opened = self.windows.alerts.open(
            (open.alert_id, open.window, owner),
            (open.spec, &title),
            (open.focus, self.seat_held),
            &mut self.windows.holds,
            self.shell,
            self.compositor,
        );
        if opened {
            Ok(())
        } else {
            Err(Errno::OutOfMemory)
        }
    }

    fn alert_withdrawn(&mut self, alert_id: u64) {
        self.windows.alerts.withdraw(
            alert_id,
            &mut self.windows.holds,
            self.shell,
            self.compositor,
        );
    }

    fn pick_requested(
        &mut self,
        window_id: u64,
        purpose: &PickPurpose,
        focus: bool,
    ) -> Result<(), Errno> {
        // Only the lock or a system prompt refuses a pick: a picker with the
        // keyboard holds no other application's window, so another's opens
        // beside it, beneath unless its application earned the front.
        if self.seat_held && !self.picker.holds_keyboard(self.shell.router().focused()) {
            return Err(Errno::SeatBusy);
        }
        // The engine already validated ownership and bounded the picks its
        // application has open; the picker brings the UI up under the
        // session's authority, refusing fail-closed when it cannot.
        let owner = self.windows.owner_of(window_id).ok_or(Errno::NotFound)?;
        let speaker = self.titled_by(owner, |speaker| String::from(speaker.name()));
        let ask = PickAsk {
            window_id,
            held: self.windows.wm_id(window_id),
            speaker: &speaker,
            purpose,
            focus,
        };
        match self.picker.begin(&ask, self.shell, self.compositor) {
            Ok((pick, by)) => {
                // The picker holds its requester as an owner-modal dialog
                // does, and nothing else.
                if let Some(held) = ask.held {
                    self.windows.hold_for_pick(pick, held, by);
                }
                Ok(())
            }
            Err(Errno::Busy) => {
                self.note_window_refused(
                    (PICK_REFUSED, PICK_REFUSED_MESSAGE),
                    (Some(owner), window_id),
                    PICKS_SHOWN,
                );
                Err(Errno::Busy)
            }
            Err(err) => Err(err),
        }
    }

    fn pick_refused(&mut self, caller: ProcId, window_id: u64, reason: &'static str) {
        self.note_window_refused(
            (PICK_REFUSED, PICK_REFUSED_MESSAGE),
            (Some(caller), window_id),
            reason,
        );
    }

    fn focused_window(&self) -> Option<u64> {
        self.windows.focused(self.shell)
    }

    fn raise_requested(&mut self, window_id: u64) -> Result<(), Errno> {
        // Nothing comes forward over the lock, the picker, a prompt, or a
        // drag the user is still carrying; a held window is its holder's.
        if self.seat_held || self.shell.drag_active() || self.windows.is_held(window_id) {
            let owner = self.windows.owner_of(window_id);
            self.note_window_refused(
                (RAISE_REFUSED, RAISE_REFUSED_MESSAGE),
                (owner, window_id),
                "seat held",
            );
            return Err(Errno::SeatBusy);
        }
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        if !self.shell.raise_window(self.compositor, wm) {
            return Err(Errno::NotFound);
        }
        self.note_window(
            (WINDOW_RAISED, WINDOW_RAISED_MESSAGE),
            (self.windows.owner_of(window_id), window_id),
        );
        Ok(())
    }

    fn raise_refused(&mut self, caller: ProcId, window_id: u64) {
        self.note_window_refused(
            (RAISE_REFUSED, RAISE_REFUSED_MESSAGE),
            (Some(caller), window_id),
            "not the user's doing",
        );
    }

    fn drag_requested(&mut self, window_id: u64, items: &DragItems) -> Result<(), Errno> {
        // A drag may not take the pointer from the lock, the picker, a prompt
        // or a menu, one lent the window it would start in among them, nor
        // start in a held window.
        if self.seat_held || self.menu.is_open() || self.windows.is_held(window_id) {
            return Err(Errno::SeatBusy);
        }
        let wm = self.windows.wm_id(window_id).ok_or(Errno::NotFound)?;
        self.shell
            .begin_drag(self.compositor, window_id, wm, *items)
    }

    fn drag_verdict(
        &mut self,
        window_id: u64,
        serial: u32,
        verdict: Option<DropOperation>,
    ) -> Result<(), Errno> {
        // An answer to a report the pointer has moved on from is not shown;
        // the application is answering a newer one too.
        self.shell
            .drag_verdict(self.compositor, window_id, serial, verdict);
        Ok(())
    }

    fn drop_landing(&mut self, window_id: u64, serial: u32, step: &LandingStep) {
        self.windows.landings.push((window_id, serial, *step));
    }

    fn save_offer_answered(
        &mut self,
        window_id: u64,
        serial: u32,
        accepts: bool,
    ) -> Result<(), Errno> {
        // An answer to an offer the pointer has moved on from is not shown.
        self.shell
            .save_offer_answered(self.compositor, window_id, serial, accepts);
        Ok(())
    }

    fn items_offer_answered(
        &mut self,
        window_id: u64,
        serial: u32,
        verdict: Option<DropOperation>,
    ) -> Result<(), Errno> {
        // An answer to an offer the pointer has moved on from is not shown.
        self.shell
            .items_offer_answered(self.compositor, window_id, serial, verdict);
        Ok(())
    }

    fn file_offer_answered(
        &mut self,
        window_id: u64,
        serial: u32,
        places: bool,
    ) -> Result<(), Errno> {
        // An answer to an offer the pointer has moved on from is not shown.
        self.shell
            .file_offer_answered(self.compositor, window_id, serial, places);
        Ok(())
    }

    fn offered_file(&self, window_id: u64, serial: u32) -> Result<&str, Errno> {
        self.shell.offered_file(window_id, serial)
    }

    fn offered_count(&self, window_id: u64, drag: u32) -> Result<u32, Errno> {
        let items = self.shell.offered_items(window_id, drag)?;
        u32::try_from(items.len()).map_err(|_| Errno::OutOfRange)
    }

    fn offered_item(
        &self,
        window_id: u64,
        drag: u32,
        index: u32,
    ) -> Result<OfferedItem<'_>, Errno> {
        self.shell.offered_item(window_id, drag, index)
    }

    fn save_into(
        &mut self,
        caller: ProcId,
        window_id: u64,
        serial: u32,
        location: u64,
    ) -> Result<(), Errno> {
        // Read before anything is decided, which consumes it whatever follows,
        // so a refusal leaves nothing pending for the caller's life.
        let located = (location != 0).then(|| self.relay.locate(location, caller));
        if self.windows.owner_of(window_id) != Some(caller) {
            self.note_save_into(caller, Err("not the caller's window"));
            return Err(Errno::NotFound);
        }
        let folder = match located {
            Some(Ok(folder)) => Some(folder),
            Some(Err(err)) => {
                self.note_save_into(caller, Err("the folder could not be reached"));
                self.picker.save_folder_answered(
                    (window_id, serial),
                    None,
                    self.shell,
                    self.compositor,
                )?;
                return Err(err);
            }
            None => None,
        };
        let named = folder.is_some();
        let answered = self.picker.save_folder_answered(
            (window_id, serial),
            folder,
            self.shell,
            self.compositor,
        );
        match answered {
            Ok(()) if named => self.note_save_into(caller, Ok(())),
            Ok(()) => {}
            Err(_) => self.note_save_into(caller, Err("no save waits on that drop")),
        }
        answered
    }

    fn hand_over_requested(
        &mut self,
        desk: &mut dyn HandOverDesk,
        (caller, app): (ProcId, Option<&AttestedApp>),
        run_path: &str,
        target: &HandOverTarget,
    ) -> Result<HandOverOutcome, Errno> {
        // The same funnel the desktop's own launches take, so a launcher that
        // is not the desktop cannot get a second instance of a bundle that
        // declares one. The resident slot is where a live instance is found:
        // an application with no icon-bar presence has no application-scoped
        // route, which is the same reason a bare launch cannot ask it for its
        // default action.
        let bundle = tairix_appstore::bundle_of_entry(run_path).unwrap_or(run_path);
        // Only a folder or a document may be a RISC OS launch, so only one asks
        // what the installed programs say of the bundle.
        let handler = match target {
            HandOverTarget::Application(_)
            | HandOverTarget::Document(_)
            | HandOverTarget::RegisteredDocument { .. } => self.riscos.handler(bundle),
            HandOverTarget::Bare | HandOverTarget::Pane(_) => None,
        };
        match (handler, target) {
            (Some(handler), _) => {
                return self.riscos_hand_over(desk, (caller, app), run_path, &handler, target)
            }
            // Only the bundle claiming RISC OS applications runs one, and no
            // bundle is known to before the installed programs are.
            (
                None,
                HandOverTarget::Application(HandOverApplication { grant, .. })
                | HandOverTarget::RegisteredDocument {
                    document: HandOverDocument { grant, .. },
                    ..
                },
            ) => {
                self.relay.decline(grant.get(), caller);
                if !self.riscos.ready() {
                    return Err(Errno::Busy);
                }
                self.note_riscos_refused(app, "a RISC OS launch by a bundle running none");
                return Err(Errno::NotSupported);
            }
            _ => {}
        }
        let running = self.apps.resident(bundle);
        let one_instance = self.apps.runs_one_instance(bundle);
        // The grant is redeemed only as the caller's own, so a caller naming
        // a delegation somebody else minted to the session gets nothing.
        let launch = match target {
            HandOverTarget::Bare
            | HandOverTarget::Application(_)
            | HandOverTarget::RegisteredDocument { .. } => None,
            HandOverTarget::Document(doc) => Some(LaunchTarget::Document {
                name: &doc.name,
                authority: DocumentAuthority::Delegated {
                    grant: doc.grant.get(),
                    from: caller,
                },
                writable: doc.writable,
            }),
            HandOverTarget::Pane(pane) => Some(LaunchTarget::Pane(pane.as_str())),
        };
        let activation = self.hand_over_activation(desk, caller);
        if activation == Activation::Withheld && running.is_some() {
            let caller = self.apps.attested_identity(caller);
            tairix_log::log(
                self.shell.audit(),
                &tairix_log::Event {
                    level: tairix_log::Level::Info,
                    id: HAND_OVER_WITHHELD,
                    message: HAND_OVER_WITHHELD_MESSAGE,
                    fields: &[
                        Field {
                            key: "caller",
                            value: FieldValue::Str(
                                caller.as_ref().map_or("", |app| app.name.as_str()),
                            ),
                        },
                        Field {
                            key: "bundle",
                            value: FieldValue::Str(bundle),
                        },
                    ],
                },
            );
        }
        let mut reach = DeskReach {
            desk,
            host: self,
            activation,
        };
        match resolve_launch(&mut reach, running, one_instance, launch) {
            Launch::Reused { .. } => Ok(HandOverOutcome::Reached),
            // Nothing took it, so the caller launches the bundle itself — and
            // with a document that is the only thing that still shows it. The
            // grant it sent was for the session to hand on, so it is consumed.
            Launch::Spawn => {
                if let HandOverTarget::Document(document) = target {
                    self.relay.decline(document.grant.get(), caller);
                }
                Ok(HandOverOutcome::NotRunning)
            }
        }
    }

    fn riscos_applications(
        &mut self,
        app: Option<&AttestedApp>,
        filetype: tairix_abi::fs::Filetype,
        out: &mut [tairix_abi::window_ipc::RegisteredApplication;
                 tairix_abi::window_ipc::RISCOS_APPLICATIONS_MAX],
    ) -> Result<usize, Errno> {
        if !self.riscos.ready() {
            return Err(Errno::Busy);
        }
        if !app.is_some_and(|app| self.riscos.is_file_surface(app)) {
            self.note_riscos_refused(app, "the applications claiming a filetype");
            return Err(Errno::PermissionDenied);
        }
        Ok(self.riscos.registry().claimants(filetype, out))
    }

    fn riscos_application_seen(
        &mut self,
        caller: ProcId,
        app: Option<&AttestedApp>,
        location: u64,
    ) -> Result<(core::num::NonZeroU32, tairix_abi::window_ipc::RiscOsChoices), Errno> {
        // Read before anything is decided, which consumes it whatever follows.
        let located = self.relay.locate(location, caller);
        if !self.riscos.ready() {
            return Err(Errno::Busy);
        }
        if !app.is_some_and(|app| self.riscos.is_file_surface(app)) {
            self.note_riscos_refused(app, "an application's sighting");
            return Err(Errno::PermissionDenied);
        }
        let path = located?;
        let leaf = tairix_path::leaf_name(&path);
        if !tairix_abi::fs::is_riscos_application_name(leaf) {
            return Err(Errno::OutOfRange);
        }
        let own = registry::own_storage(&path, self.riscos.home());
        let entry = self.riscos.registry().seen(&path, own)?;
        Ok((entry.key, entry.choices))
    }

    fn remember_riscos_choices(
        &mut self,
        app: Option<&AttestedApp>,
        application: core::num::NonZeroU32,
        change: tairix_abi::window_ipc::RiscOsChoicesChange,
    ) -> Result<tairix_abi::window_ipc::RiscOsChoices, Errno> {
        if !self.riscos.ready() {
            return Err(Errno::Busy);
        }
        let permitted = app
            .is_some_and(|app| self.riscos.is_file_surface(app) || self.riscos.is_handler_app(app));
        if !permitted {
            self.note_riscos_refused(app, "an application's choices kept");
            return Err(Errno::PermissionDenied);
        }
        let registry = self.riscos.registry();
        registry.choose(application, change)?;
        let path = registry.path_of(application).ok_or(Errno::NotFound)?;
        Ok(registry.choices_of(path))
    }

    fn place_dropped(
        &mut self,
        desk: &mut dyn HandOverDesk,
        caller: ProcId,
        into: Result<(ProcId, tairix_window::Placement), Errno>,
        file: PlacedFile<'_>,
    ) -> Result<(), Errno> {
        let grant = file.grant.get();
        let (app, placement) = match into {
            Ok(into) => into,
            Err(err) => {
                self.relay.decline(grant, caller);
                return Err(err);
            }
        };
        // Relayed read-only and only as a regular file: a placed file is read
        // into a document, never written, and a pipe end is no file. The drop
        // is the user's, so its target may come forward as a launch would.
        let activation = self.hand_over_activation(desk, caller);
        let relay = &mut *self.relay;
        let mut refused = None;
        let taken = desk.hand_over(app, activation, &mut || {
            let grant = relay
                .relay(
                    DocumentAuthority::Delegated {
                        grant,
                        from: caller,
                    },
                    false,
                    app,
                )
                .inspect_err(|&err| refused = Some(err))?;
            Ok(OpenEntry::Placed {
                placement,
                name: *file.name,
                grant,
            })
        });
        if taken {
            return Ok(());
        }
        self.relay.decline(grant, caller);
        Err(refused.unwrap_or(Errno::NotFound))
    }

    fn reveal_requested(
        &mut self,
        desk: &mut dyn HandOverDesk,
        caller: ProcId,
        window_id: u64,
        location: u64,
    ) -> Result<(), Errno> {
        // Decided before the location is read, which consumes it whatever
        // follows, so a refusal leaves nothing pending for the caller's life.
        let permitted = if self.windows.owner_of(window_id) == Some(caller) {
            self.require_user(window_id)
                .map_err(|err| (err, "the user is not working in the window"))
        } else {
            Err((Errno::NotFound, "the window is not the caller's"))
        };
        let located = self
            .relay
            .locate(location, caller)
            .map_err(|err| (err, "the document could not be located"));
        let path = match permitted.and(located) {
            Ok(path) => path,
            Err((err, reason)) => {
                self.note_reveal_refused(caller, reason);
                return Err(err);
            }
        };
        // Reached exactly as the desktop's own launches reach it, so a folder
        // the file manager already shows is brought forward, not opened twice.
        let bundle = tairix_appstore::bundle_of_entry(tairix_abi::FILES_RUN_PATH)
            .unwrap_or(tairix_abi::FILES_RUN_PATH);
        let running = self.apps.resident(bundle);
        let one_instance = self.apps.runs_one_instance(bundle);
        let activation = self.hand_over_activation(desk, caller);
        let mut reach = DeskReach {
            desk,
            host: self,
            activation,
        };
        match resolve_launch(
            &mut reach,
            running,
            one_instance,
            Some(LaunchTarget::Path(&path)),
        ) {
            Launch::Reused { .. } => Ok(()),
            // Spawning on an application's behalf would lend it the
            // desktop's own launch authority.
            Launch::Spawn => {
                self.note_reveal_refused(caller, "no file manager is running");
                Err(Errno::NotFound)
            }
        }
    }

    fn app_bar_declared(&mut self, owner: ProcId, bar: &AppBar) -> Result<(), Errno> {
        // The engine attested the caller and bounded the declaration; the
        // icon-bar service records it, and the strip is re-resolved from the
        // dirty latch before the next present.
        self.apps.app_bar_declared(owner, bar)?;
        self.follow_app_bar_menu(owner, bar);
        Ok(())
    }

    fn hosted_slot_declared(
        &mut self,
        owner: ProcId,
        slot: &HostedSlot,
        pixels: &[u8],
    ) -> Result<(), Errno> {
        let picture = self.hosted_picture(&slot.picture, pixels)?;
        self.apps.hosted_slot_declared(owner, slot, picture)
    }

    fn hosted_drag_requested(&mut self, drag: &HostedDrag, pixels: &[u8]) -> Result<(), Errno> {
        let wm = self.windows.wm_id(drag.window_id).ok_or(Errno::NotFound)?;
        let picture = match &drag.look {
            HostedDragLook::Picture(picture) => Some(self.hosted_picture(picture, pixels)?),
            HostedDragLook::Unseen | HostedDragLook::Band { .. } => None,
        };
        self.shell
            .carry_guest_drag(self.compositor, wm, *drag, picture)
    }

    fn hosted_drag_dropped(&mut self, window_id: u64) -> Result<(), Errno> {
        if self.shell.drop_guest_drag_from(self.compositor, window_id) {
            Ok(())
        } else {
            Err(Errno::NotFound)
        }
    }

    fn hosted_slot_withdrawn(&mut self, owner: ProcId, slot_id: u64) {
        self.apps.hosted_slot_withdrawn(owner, slot_id);
        self.menu.dismiss_slot(owner, slot_id);
    }

    fn window_slot_set(&mut self, owner: ProcId, window_id: u64, slot_id: u64) {
        self.apps.window_slot_set(owner, window_id, slot_id);
    }

    fn app_bar_withdrawn(&mut self, owner: ProcId) {
        self.apps.app_bar_withdrawn(owner);
        // A question the slot asked has no one left to tell, and the serve loop
        // holds the prompt.
        self.windows.withdrawn.push(owner);
    }

    fn backdrop_blur_set(&mut self, window_id: u64, radius_px: u16) {
        // The engine attested the caller and validated that the window is
        // one of its own, and bounded the radius on decode; the effect
        // reaches only the window's own rectangle, so the compositor needs
        // no further authority to apply it. A window the session no longer
        // has a record for frosts nothing rather than guessing which
        // window was meant.
        if let Some(record) = self.windows.records.get(&window_id) {
            self.compositor.set_backdrop_blur(record.wm, radius_px);
        }
    }

    fn desktop(&mut self) -> Result<DesktopInfo, Errno> {
        desktop_info(self.compositor, self.shell)
    }

    fn wallpaper_catalog(&mut self) -> &[WallpaperName] {
        self.wallpapers.catalog()
    }

    fn cursor_sets(&mut self) -> &[CursorSetName] {
        self.cursor_sets
    }

    fn notify_sources(&mut self, caller: Option<&AttestedApp>) -> Result<&[BundleId], Errno> {
        self.shell.notify_sources(caller)
    }

    fn lock_screen(&mut self, caller: Option<&AttestedApp>) -> Result<(), Errno> {
        self.shell.request_lock(caller)
    }

    fn zone_store(&mut self, to: ProcId, caller: Option<&AttestedApp>) -> Result<u64, Errno> {
        let fd = self.shell.zone_store_descriptor(caller, to)?;
        self.relay.relay(DocumentAuthority::Held { fd }, false, to)
    }

    fn documents_folder_requested(
        &mut self,
        owner: ProcId,
        app: Option<&AttestedApp>,
    ) -> Result<(), Errno> {
        let named = app.ok_or(before::NO_APPLICATION).and_then(|app| {
            let name = self.documents.named(app).ok_or(before::NOT_DECLARED)?;
            tairix_path::validate_visible_name(&name).map_err(|_| before::NOT_A_NAME)?;
            Ok((app, name))
        });
        match named {
            Ok((app, name)) => {
                self.documents.ask(DocumentsAsk {
                    owner,
                    app: *app,
                    name,
                });
                Ok(())
            }
            Err(why) => {
                documents::note(self.shell.audit(), app, Err(why));
                Err(Errno::PermissionDenied)
            }
        }
    }

    fn documents_folder_refused(&mut self, _caller: ProcId, app: Option<&AttestedApp>) {
        documents::note(self.shell.audit(), app, Err(before::OWED));
    }

    fn authorise_requested(
        &mut self,
        caller: Option<&AttestedApp>,
        asker: AuthoriseFor,
        task: &SystemTask,
    ) -> Result<(), Errno> {
        let component = crate::systask::Component::of(task);
        if !self
            .shell
            .component_only(caller, component.bundle_id(), "authorise")
        {
            return Err(Errno::PermissionDenied);
        }
        let Some(desk) = self.authorise.as_mut() else {
            return Err(Errno::NotSupported);
        };
        // The prompt takes the seat as it opens, so none opens over the lock,
        // a picker with the keyboard, or another prompt.
        if self.seat_held || desk.prompt.is_up() {
            return Err(Errno::SeatBusy);
        }
        let request = crate::systask::request_for(task, crate::elevate::Asker::App(asker))?;
        // The seat was free, so the only prompt that cannot come up is one the
        // compositor had no room for.
        if desk
            .prompt
            .ask(request, desk.elevator, self.shell, self.compositor)
        {
            Ok(())
        } else {
            Err(Errno::OutOfMemory)
        }
    }

    fn preview_render_requested(
        &mut self,
        caller: Option<&AttestedApp>,
        window_id: u64,
        region: ClientRegion,
        request: PreviewSize,
    ) -> Result<(), Errno> {
        // Which savers a user installed is theirs, and their pictures say so.
        if matches!(request.subject, PreviewSubject::Screensaver(_))
            && !self.shell.settings_only(caller, "screensaver-preview")
        {
            return Err(Errno::PermissionDenied);
        }
        // The engine has checked the window and refused a duplicate; bounding
        // the renders, resolving the subject, mapping the region and getting
        // the decode off this loop are the session's.
        self.wallpapers.render(window_id, region, request)?;
        if matches!(request.subject, PreviewSubject::Screensaver(_))
            && self.shell.take_savers_unshown()
        {
            let listed = self.screensaver.map_or(0, |serve| serve.savers.total());
            tairix_log::log(
                self.shell.audit(),
                &tairix_log::Event {
                    level: tairix_log::Level::Info,
                    id: crate::saver::SAVER_CATALOGUE_SHOWN,
                    message: crate::saver::SAVER_CATALOGUE_SHOWN_MESSAGE,
                    fields: &[Field {
                        key: "savers",
                        value: FieldValue::UnsignedInt(u64::from(listed)),
                    }],
                },
            );
        }
        Ok(())
    }

    fn screensaver_entry(
        &mut self,
        caller: Option<&AttestedApp>,
        index: u16,
        out: &mut [u8; WINDOW_SCREENSAVER_REPLY_MAX],
    ) -> usize {
        let Some(serve) = self.screensaver else {
            return encode_screensaver_reply(out, Err(Errno::NotSupported));
        };
        // Which savers a user installed is theirs, so only the pane that
        // chooses among them may read the list.
        if !self.shell.settings_only(caller, "screensaver-catalogue") {
            return encode_screensaver_reply(out, Err(Errno::PermissionDenied));
        }
        // Read again once a listing reaches the end, so the stores move
        // under the next listing rather than this one.
        if index.saturating_add(1) >= serve.savers.total() {
            self.shell.note_savers_listed();
        }
        match serve.savers.entry(index) {
            Some((entry, options)) => {
                encode_screensaver_reply(out, Ok((serve.savers.total(), &entry, options)))
            }
            None => encode_screensaver_reply(out, Err(Errno::NotFound)),
        }
    }

    fn screensaver_preview_requested(
        &mut self,
        caller: Option<&AttestedApp>,
        document: &str,
    ) -> Result<(), Errno> {
        let Some(serve) = self.screensaver else {
            return Err(Errno::NotSupported);
        };
        self.shell.request_screensaver_preview(
            caller,
            document,
            (serve.settings, !self.seat_held && serve.owns_screen),
        )
    }
}

/// The desktop `compositor` composites, as the window channel reports it
/// to an application.
///
/// One definition for both directions: the answer an application's query
/// receives, and the announcement the session pushes when any of it
/// changes. Every fact comes from the compositor — it owns the output it
/// scans out to, that output's density, and the theme the desktop is
/// actually drawn with, accessibility axes and text all — so an application
/// reads the very values the desktop draws itself with rather than a copy
/// that could drift; `machine_zone` is the machine's own, which the session
/// holds.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for an output the record cannot describe: a
/// zero-sized screen, or a density outside the percentage the wire
/// carries. The query is refused rather than answered with a plausible
/// guess, so an application never lays itself out to a screen that is not
/// there.
pub fn desktop_info(compositor: &Compositor, shell: &DesktopShell) -> Result<DesktopInfo, Errno> {
    let screen = compositor.screen_rect();
    let output = compositor.mode();
    let work = shell.work_area(compositor);
    let scale = u16::try_from(compositor.scale().percent()).map_err(|_| Errno::OutOfRange)?;
    let theme = compositor.theme();
    let fonts = theme.fonts();
    Ok(
        DesktopInfo::new(screen.width, screen.height, scale, theme.appearance())?
            .with_output(output.width_px, output.height_px)?
            .with_work_area(work.width, work.height)?
            .with_axes(
                theme.contrast(),
                theme.density(),
                Motion::from_reduced(theme.motion().reduced_motion()),
            )
            .with_double_click(compositor.double_click())?
            .with_text(DesktopText::new(fonts.ui_family(), fonts.base_size_px()).ok())
            .with_machine_zone(shell.machine_zone())
            .with_zone(shell.clock_zone())
            .with_refresh(compositor.refresh_rate())
            .with_settings_generation(shell.settings_generation()),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tairix_abi::driver::display::{
        DamageList, DamageRect, DisplayFormat, DisplayMode, DisplayPower,
    };
    use tairix_abi::window_ipc::{
        AppMenuItem, AppMenuLabel, AppMenuRow, DocumentName, HandOverDocument,
    };
    use tairix_abi::DriverError;
    use tairix_reclaim::{PressureBand, ReportedPressure};
    use tairix_taskbar::TaskbarConfig;
    use tairix_window::WindowHost;
    use tairix_wm::{InputEvent, PointerButton, ResizeEdge};

    use crate::tests::{whole, window_owner};
    use alloc::string::String;
    use alloc::vec;
    use tairix_window::OpenEntry;

    /// A resizable window declaring no minimum client extent of its own, so
    /// only the window manager's furniture floor bounds a drag.
    const RESIZABLE: WindowSizing = WindowSizing::Resizable {
        min_width_px: 0,
        min_height_px: 0,
        max_width_px: 0,
        max_height_px: 0,
    };

    fn mode(width: u32, height: u32, format: DisplayFormat) -> DisplayMode {
        DisplayMode {
            width_px: width,
            height_px: height,
            stride_bytes: width * 4,
            format,
        }
    }

    fn desktop() -> (DesktopShell, Compositor) {
        let shell = crate::tests::shell_for(TaskbarConfig::bottom_bar(640, 480));
        let compositor = Compositor::new(
            mode(640, 480, DisplayFormat::Rgba8888),
            shell.session().active_theme().clone(),
            crate::tests::test_chrome_cache(),
            crate::tests::test_frost_cache(),
            crate::tests::test_pressure(),
        )
        .expect("compositor builds");
        (shell, compositor)
    }

    /// A picker slot recording the bridge's calls: these tests exercise
    /// the window lifecycle, not the picker (which has its own suite in
    /// `crate::tests`), so the slot only observes.
    #[derive(Default)]
    struct RecordingSlot {
        begun: alloc::vec::Vec<u64>,
        aborted: alloc::vec::Vec<u64>,
        /// The window a begun pick shows, where a test names one; otherwise
        /// one is made for it.
        shows: Option<WindowId>,
        /// Whether a picker has the keyboard.
        keyboard: bool,
        /// What a pick is refused with instead of beginning, if anything.
        refuse: Option<Errno>,
        /// The dropped save the slot awaits a folder for, and every folder
        /// it was told.
        awaits: Option<(u64, u32)>,
        folders: alloc::vec::Vec<((u64, u32), Option<String>)>,
    }

    impl crate::picker::PickerSlot for RecordingSlot {
        fn begin(
            &mut self,
            ask: &PickAsk<'_>,
            _shell: &mut DesktopShell,
            compositor: &mut Compositor,
        ) -> Result<(PickId, WindowId), Errno> {
            if let Some(refused) = self.refuse {
                return Err(refused);
            }
            self.begun.push(ask.window_id);
            let pick = PickId::numbered(u64::try_from(self.begun.len()).expect("a few picks"));
            let shows = self.shows.unwrap_or_else(|| comp_window(compositor));
            Ok((pick, shows))
        }

        fn holds_keyboard(&self, _focused: Option<WindowId>) -> bool {
            self.keyboard
        }

        fn abort_for(
            &mut self,
            window_id: u64,
            _shell: &mut DesktopShell,
            _compositor: &mut Compositor,
        ) {
            self.aborted.push(window_id);
        }

        fn save_folder_answered(
            &mut self,
            dropped: (u64, u32),
            folder: Option<String>,
            _shell: &mut DesktopShell,
            _compositor: &mut Compositor,
        ) -> Result<(), Errno> {
            if self.awaits != Some(dropped) {
                return Err(Errno::NotFound);
            }
            self.folders.push((dropped, folder));
            Ok(())
        }
    }

    /// A desktop that listed no store: it offers nothing and renders
    /// nothing, which is what a machine with no shipped pictures looks
    /// like.
    struct NoStore;

    impl WallpaperService for NoStore {
        fn catalog(&self) -> &[WallpaperName] {
            &[]
        }

        fn render(
            &mut self,
            _w: u64,
            _r: ClientRegion,
            _request: PreviewSize,
        ) -> Result<(), Errno> {
            Err(Errno::NotFound)
        }
    }

    /// A wallpaper service recording the bridge's calls: these tests
    /// exercise the window lifecycle, not the gallery (whose own policy is
    /// `crate::wallpaper`'s suite), so it only observes.
    #[derive(Default)]
    struct RecordingGallery {
        catalog: alloc::vec::Vec<WallpaperName>,
        rendered: alloc::vec::Vec<(u64, PreviewSize)>,
    }

    impl WallpaperService for RecordingGallery {
        fn catalog(&self) -> &[WallpaperName] {
            &self.catalog
        }

        fn render(
            &mut self,
            window_id: u64,
            _region: ClientRegion,
            request: PreviewSize,
        ) -> Result<(), Errno> {
            self.rendered.push((window_id, request));
            Ok(())
        }
    }

    /// An icon-bar seam that records what the bridge relayed: these tests
    /// exercise the window lifecycle, and the icon bar has its own suite in
    /// `crate::tests`.
    #[derive(Default)]
    struct RecordingBar {
        declared: Vec<ProcId>,
        withdrawn: Vec<ProcId>,
        /// The resident instance each bundle resolves to, if a test wires one.
        residents: Vec<(alloc::string::String, ProcId)>,
        /// The name and bundle every owner attests as, if a test wires one.
        attested: Option<(&'static str, &'static str)>,
        /// Every guest slot presented, with its picture as the host
        /// validated it.
        hosted: Vec<(ProcId, u64, Surface)>,
        /// The guest each host's slot is labelled with, if a test wires one.
        labels: Vec<(ProcId, u64, &'static str)>,
    }

    impl AppBarBridge for RecordingBar {
        fn app_bar_declared(&mut self, owner: ProcId, _bar: &AppBar) -> Result<(), Errno> {
            self.declared.push(owner);
            Ok(())
        }

        fn hosted_slot_declared(
            &mut self,
            owner: ProcId,
            slot: &HostedSlot,
            picture: Surface,
        ) -> Result<(), Errno> {
            self.hosted.push((owner, slot.slot_id, picture));
            Ok(())
        }

        fn hosted_slot_withdrawn(&mut self, _owner: ProcId, _slot_id: u64) {}

        fn hosted_label(&self, owner: ProcId, slot_id: u64) -> Option<String> {
            self.labels
                .iter()
                .find(|&&(host, slot, _)| (host, slot) == (owner, slot_id))
                .map(|&(_, _, label)| String::from(label))
        }

        fn window_slot_set(&mut self, _owner: ProcId, _window_id: u64, _slot_id: u64) {}

        fn window_gone(&mut self, _window_id: u64) {}

        fn attested_identity(&self, _owner: ProcId) -> Option<tairix_taskbar::AppIdentity> {
            self.attested.map(|(name, _)| tairix_taskbar::AppIdentity {
                name: String::from(name),
                version: String::from("1.0.0"),
                purpose: None,
                author: None,
            })
        }

        fn attested_bundle(&self, _owner: ProcId) -> Option<String> {
            self.attested.map(|(_, bundle)| String::from(bundle))
        }

        fn runs_one_instance(&self, _bundle: &str) -> bool {
            true
        }

        fn resident(&self, bundle: &str) -> Option<ProcId> {
            self.residents
                .iter()
                .find(|(from, _)| from == bundle)
                .map(|(_, owner)| *owner)
        }

        fn app_bar_withdrawn(&mut self, owner: ProcId) {
            self.withdrawn.push(owner);
        }
    }

    /// The parts of a bridge a test leaves absent or refusing, held so the
    /// bridge can borrow them for as long as the test needs it.
    struct Absent {
        bar: RecordingBar,
        gallery: RecordingGallery,
        unserved: crate::tests::Unserved,
    }

    impl Absent {
        fn new() -> Self {
            Self {
                bar: RecordingBar::default(),
                gallery: RecordingGallery::default(),
                unserved: crate::tests::Unserved::new(),
            }
        }

        /// A bridge over `shell`, `compositor`, `windows` and `picker`, with
        /// the seat free and every other part absent or refusing.
        fn host<'a>(
            &'a mut self,
            shell: &'a mut DesktopShell,
            compositor: &'a mut Compositor,
            windows: &'a mut SessionWindows,
            picker: &'a mut dyn PickerSlot,
        ) -> ShellWindowHost<'a> {
            ShellWindowHost {
                wallpapers: &mut self.gallery,
                ..self
                    .unserved
                    .host((shell, compositor, windows), picker, &mut self.bar)
            }
        }
    }

    /// A desk recording what the host asked the engine to do, and answering
    /// with whatever a test wired.
    #[derive(Default)]
    struct RecordingDesk {
        handed: alloc::vec::Vec<(ProcId, OpenEntry)>,
        defaults: alloc::vec::Vec<ProcId>,
        /// What each hand-over or default ask let its instance bring forward.
        activations: alloc::vec::Vec<Activation>,
        /// Whether a hand-over is taken.
        takes: bool,
        /// The window each application most recently opened, if a test says.
        recent: alloc::vec::Vec<(ProcId, u64)>,
        /// The activation an application holds unspent, and where the
        /// keyboard was when it was minted, if a test says.
        unspent: Option<(ProcId, Option<u64>)>,
    }

    impl HandOverDesk for RecordingDesk {
        fn hand_over(
            &mut self,
            app: ProcId,
            activation: Activation,
            make: &mut dyn FnMut() -> Result<OpenEntry, Errno>,
        ) -> bool {
            // The engine's contract: nothing is produced for a hand-over it
            // does not take.
            if !self.takes {
                return false;
            }
            self.activations.push(activation);
            make().map(|entry| self.handed.push((app, entry))).is_ok()
        }

        fn ask_default(&mut self, app: ProcId, activation: Activation) -> bool {
            self.defaults.push(app);
            self.activations.push(activation);
            false
        }

        fn recent_window(&self, app: ProcId) -> Option<u64> {
            self.recent
                .iter()
                .find(|(held, _)| *held == app)
                .map(|(_, id)| *id)
        }

        fn spend_activation(&mut self, app: ProcId, focus: Option<u64>) -> bool {
            match self.unspent.take() {
                Some((holder, minted)) if holder == app => minted == focus,
                held => {
                    self.unspent = held;
                    false
                }
            }
        }
    }

    /// A relay that hands on whatever a test wired, recording every ask.
    #[derive(Default)]
    struct WiredRelay {
        relayed: alloc::vec::Vec<(DocumentAuthority, bool, ProcId)>,
        declined: alloc::vec::Vec<(u64, ProcId)>,
        mints: Option<u64>,
        /// Every location read, and the path one tells.
        located: alloc::vec::Vec<(u64, ProcId)>,
        location: Option<&'static str>,
        /// Every descriptor of the session's own whose path was asked.
        pathed: alloc::vec::Vec<u32>,
        /// The descriptor a redeem answers, and every one closed.
        redeems: Option<u32>,
        closed: alloc::vec::Vec<u32>,
    }

    impl DocumentRelay for WiredRelay {
        fn redeem(&mut self, _: u64, _: ProcId) -> Result<u32, Errno> {
            self.redeems.ok_or(Errno::NotSupported)
        }

        fn mint(&mut self, _: u32, _: bool, _: ProcId) -> Result<u64, Errno> {
            Err(Errno::NotSupported)
        }

        fn close(&mut self, fd: u32) {
            self.closed.push(fd);
        }

        fn relay(
            &mut self,
            authority: DocumentAuthority,
            writable: bool,
            app: ProcId,
        ) -> Result<u64, Errno> {
            self.relayed.push((authority, writable, app));
            self.mints.ok_or(Errno::NotSupported)
        }

        fn decline(&mut self, grant: u64, from: ProcId) {
            self.declined.push((grant, from));
        }

        fn locate(&mut self, location: u64, from: ProcId) -> Result<String, Errno> {
            self.located.push((location, from));
            self.location
                .map(String::from)
                .ok_or(Errno::PermissionDenied)
        }

        fn path_of(&mut self, fd: u32) -> Result<String, Errno> {
            self.pathed.push(fd);
            self.location
                .map(String::from)
                .ok_or(Errno::PermissionDenied)
        }
    }

    /// The bundle every hand-over test names.
    const HAND_OVER_BUNDLE: &str = "/System/Applications/view.app";

    /// The instance running [`HAND_OVER_BUNDLE`], when a bench has one.
    fn resident() -> ProcId {
        window_owner(1)
    }

    /// The application asking for the hand-over.
    fn caller() -> ProcId {
        window_owner(2)
    }

    /// The document the caller hands over: read-write, as its grant 31.
    fn holiday() -> HandOverTarget {
        HandOverTarget::Document(HandOverDocument {
            name: tairix_abi::window_ipc::DocumentName::new("holiday.png").expect("a valid name"),
            grant: core::num::NonZeroU64::new(31).expect("a handle"),
            writable: true,
        })
    }

    /// A broker stand-in recording which programs it was asked about; the
    /// prompt's own suite answers it.
    #[derive(Default)]
    struct CountingElevator {
        asked: alloc::vec::Vec<String>,
        tickets: tairix_greeter::Tickets,
    }

    impl crate::elevate::Elevator for CountingElevator {
        fn authorisers(&mut self, program: &str) -> tairix_greeter::Ticket {
            self.asked.push(String::from(program));
            self.tickets.issue()
        }

        fn offer(
            &mut self,
            _username: &str,
            _password: &str,
            _request: &crate::elevate::Request,
        ) -> tairix_greeter::Ticket {
            self.tickets.issue()
        }
    }

    /// A system task asked by `caller` for window 12, through a bridge that
    /// carries `prompt` when it is given one.
    fn ask_task(
        bench: &mut HandOverBench,
        prompt: Option<(&mut AuthorisePrompt, &mut CountingElevator)>,
        caller: Option<&AttestedApp>,
        task: &SystemTask,
    ) -> Result<(), Errno> {
        let mut host = ShellWindowHost {
            authorise: prompt.map(|(prompt, elevator)| AuthoriseDesk { prompt, elevator }),
            ..bench.host()
        };
        host.authorise_requested(caller, AuthoriseFor::Window(12), task)
    }

    /// The screensaver catalogue is read by the desktop's own Settings alone,
    /// one entry at a time with the options each declares, the total with
    /// every entry, and nothing past the last.
    #[test]
    fn the_screensaver_catalogue_is_read_by_settings_alone() {
        use tairix_abi::window_ipc::{decode_screensaver_reply, SaverOrigin, SaverStanding};

        let mut bench = HandOverBench::new();
        let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
        let own = AttestedApp::new("os.tairix.desktop", publisher).expect("identity");
        bench.shell.set_own_app(Some(own));
        let settings =
            AttestedApp::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher).expect("identity");
        let files = AttestedApp::new("os.tairix.files", publisher).expect("identity");
        let savers = SaverCatalog::of(alloc::vec![crate::saver::Saver {
            choice: String::from("os.tairix.saver.waves"),
            id: BundleId::new("os.tairix.saver.waves").ok(),
            bundle: String::from("/System/Screensavers/Waves.app"),
            origin: SaverOrigin::System,
            title: String::from("Waves"),
            purpose: String::from("The sea at night"),
            feeds: tairix_abi::saver::SaverFeeds::NONE,
            parallel: false,
            large_memory: false,
            options: Vec::new(),
            standing: SaverStanding::Offered,
        }]);
        let desktop = DesktopSettings::default();
        let ask = |bench: &mut HandOverBench, caller: Option<&AttestedApp>, index: u16| {
            let mut host = ShellWindowHost {
                seat_held: false,
                screensaver: Some(ScreensaverServe {
                    settings: &desktop,
                    owns_screen: true,
                    savers: &savers,
                }),
                ..bench.host()
            };
            let mut out = [0u8; WINDOW_SCREENSAVER_REPLY_MAX];
            let len = host.screensaver_entry(caller, index, &mut out);
            out[..len].to_vec()
        };
        let refusal = |bytes: &[u8]| decode_screensaver_reply(bytes).err();
        assert_eq!(
            refusal(&ask(&mut bench, Some(&files), 0)),
            Some(Errno::PermissionDenied)
        );
        assert_eq!(
            refusal(&ask(&mut bench, None, 0)),
            Some(Errno::PermissionDenied)
        );
        assert!(
            !bench.shell.take_savers_listed(),
            "a refused listing reads nothing"
        );
        let blank = ask(&mut bench, Some(&settings), 0);
        let (total, entry) = decode_screensaver_reply(&blank).expect("an entry");
        assert_eq!((total, entry.choice), (3, "blank"));
        assert!(!bench.shell.take_savers_listed(), "not before the end");
        let waves = ask(&mut bench, Some(&settings), 2);
        let (_, entry) = decode_screensaver_reply(&waves).expect("an entry");
        assert_eq!(
            (entry.choice, entry.title, entry.purpose, entry.origin),
            (
                "os.tairix.saver.waves",
                "Waves",
                "The sea at night",
                SaverOrigin::System
            )
        );
        assert!(
            bench.shell.take_savers_listed(),
            "a listing read to its end reads the stores again"
        );
        assert_eq!(
            refusal(&ask(&mut bench, Some(&settings), 3)),
            Some(Errno::NotFound)
        );
    }

    /// Only the desktop's own Settings may ask for a system task, only with
    /// the words its program takes, and only while nothing holds the seat;
    /// then the system's prompt asks who may, for Settings' window.
    #[test]
    fn a_system_task_is_asked_for_settings_alone_on_a_free_seat() {
        let mut bench = HandOverBench::new();
        let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
        let own = AttestedApp::new("os.tairix.desktop", publisher).expect("identity");
        bench.shell.set_own_app(Some(own));
        let settings =
            AttestedApp::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher).expect("identity");
        let files = AttestedApp::new("os.tairix.files", publisher).expect("identity");
        let mut prompt = AuthorisePrompt::new();
        let mut elevator = CountingElevator::default();
        let task = SystemTask::ShowAccounts;

        for (caller, refusal) in [
            (Some(&files), Errno::PermissionDenied),
            (None, Errno::PermissionDenied),
        ] {
            assert_eq!(
                ask_task(
                    &mut bench,
                    Some((&mut prompt, &mut elevator)),
                    caller,
                    &task
                ),
                Err(refusal)
            );
        }
        assert_eq!(
            ask_task(&mut bench, None, Some(&settings), &task),
            Err(Errno::NotSupported),
            "a bridge that serves nothing asks nothing"
        );
        bench.seat_held = true;
        assert_eq!(
            ask_task(
                &mut bench,
                Some((&mut prompt, &mut elevator)),
                Some(&settings),
                &task
            ),
            Err(Errno::SeatBusy)
        );
        bench.seat_held = false;
        let malformed = SystemTask::ChangeAccount(
            tairix_abi::elevate::ElevateWords::new(&["--lock", "ada"]).expect("within bounds"),
        );
        assert_eq!(
            ask_task(
                &mut bench,
                Some((&mut prompt, &mut elevator)),
                Some(&settings),
                &malformed
            ),
            Err(Errno::OutOfRange)
        );
        assert!(
            !prompt.is_up() && elevator.asked.is_empty(),
            "nothing was asked"
        );

        assert_eq!(
            ask_task(
                &mut bench,
                Some((&mut prompt, &mut elevator)),
                Some(&settings),
                &task
            ),
            Ok(())
        );
        let pending = prompt.pending().expect("the prompt is up");
        assert_eq!(pending.requester, crate::config::SETTINGS_LABEL);
        assert_eq!(
            pending.asker,
            Some(crate::elevate::Asker::App(AuthoriseFor::Window(12)))
        );
        assert_eq!(elevator.asked, core::slice::from_ref(&pending.program));
        assert_eq!(
            ask_task(
                &mut bench,
                Some((&mut prompt, &mut elevator)),
                Some(&settings),
                &task
            ),
            Err(Errno::SeatBusy),
            "one question at a time"
        );
    }

    /// Only the file manager may ask to eject: Settings, another application,
    /// one claiming the file manager's identifier under another key and a
    /// caller running no verified bundle are refused before anything is asked,
    /// and the file manager's asking puts the prompt up, naming it.
    #[test]
    fn an_eject_is_asked_for_the_file_manager_alone() {
        let mut bench = HandOverBench::new();
        let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
        let stranger = tairix_abi::PublisherId::from_raw([2; 32]);
        let own = AttestedApp::new("os.tairix.desktop", publisher).expect("identity");
        bench.shell.set_own_app(Some(own));
        let files = AttestedApp::new(crate::systask::FILES_BUNDLE, publisher).expect("identity");
        let settings =
            AttestedApp::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher).expect("identity");
        let paint = AttestedApp::new("os.tairix.paint", publisher).expect("identity");
        let impostor = AttestedApp::new(crate::systask::FILES_BUNDLE, stranger).expect("identity");
        let mut prompt = AuthorisePrompt::new();
        let mut elevator = CountingElevator::default();
        let eject = SystemTask::Eject(
            tairix_abi::elevate::ElevateWords::new(&[
                "id::07070707-0707-0707-0707-070707070707/",
                "usb1",
            ])
            .expect("within bounds"),
        );

        for caller in [Some(&settings), Some(&paint), Some(&impostor), None] {
            assert_eq!(
                ask_task(
                    &mut bench,
                    Some((&mut prompt, &mut elevator)),
                    caller,
                    &eject
                ),
                Err(Errno::PermissionDenied),
                "{caller:?}"
            );
        }
        assert!(
            !prompt.is_up() && elevator.asked.is_empty(),
            "nothing was asked"
        );
        assert_eq!(
            ask_task(
                &mut bench,
                Some((&mut prompt, &mut elevator)),
                Some(&files),
                &eject
            ),
            Ok(())
        );
        let pending = prompt.pending().expect("the prompt is up");
        assert_eq!(pending.requester, crate::config::FILES_LABEL);
        assert_eq!(elevator.asked, core::slice::from_ref(&pending.program));
    }

    /// An application that exits takes the question its icon-bar slot asked
    /// down unanswered: the bridge any exit is torn down through cannot reach
    /// the prompt, so it records the slot for the serve loop.
    ///
    /// Regression: only a window's question was taken down, so a slot's prompt
    /// outlived its application, still holding the seat.
    #[test]
    fn an_application_that_exits_takes_its_slots_question_down() {
        use tairix_abi::window_ipc::{AppBarClick, WindowRequest};

        let mut bench = HandOverBench::new();
        let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
        let own = AttestedApp::new("os.tairix.desktop", publisher).expect("identity");
        bench.shell.set_own_app(Some(own));
        let files = AttestedApp::new(crate::systask::FILES_BUNDLE, publisher).expect("identity");
        let mut server = tairix_window::WindowServer::new(Mapper(0), window_owner(0x5D), u64::MAX);
        let mut prompt = AuthorisePrompt::new();
        let mut elevator = CountingElevator::default();
        let eject = SystemTask::Eject(
            tairix_abi::elevate::ElevateWords::new(&[
                "id::07070707-0707-0707-0707-070707070707/",
                "usb1",
            ])
            .expect("within bounds"),
        );
        {
            let mut host = ShellWindowHost {
                seat_held: false,
                authorise: Some(AuthoriseDesk {
                    prompt: &mut prompt,
                    elevator: &mut elevator,
                }),
                ..bench.host()
            };
            for request in [
                WindowRequest::SetAppBar(AppBar {
                    event_endpoint: tairix_abi::window_ipc::event_endpoint_for(1),
                    ..crate::tests::app_bar(AppBarClick::Open)
                }),
                WindowRequest::Authorise {
                    window_id: None,
                    task: eject,
                },
            ] {
                let reply = served(&mut server, &mut host, &mut Caller(Some(files)), &request);
                assert_eq!(tairix_abi::reply::decode_status_reply(&reply), Ok(()));
            }
        }
        let slot = AuthoriseFor::Slot(window_owner(1));
        assert_eq!(
            prompt.pending().and_then(|request| request.asker),
            Some(crate::elevate::Asker::App(slot))
        );

        server.client_exited(&mut bench.host(), window_owner(1));
        for owner in bench.windows.take_withdrawn() {
            prompt.abort_for(AuthoriseFor::Slot(owner), &mut bench.compositor);
        }
        assert!(!prompt.is_up(), "the question went with its application");
        assert!(prompt.take_concluded().is_empty(), "with nobody to tell");
        assert!(
            bench.windows.take_withdrawn().is_empty(),
            "each exit is answered once"
        );
    }

    /// A session serving hand-overs: its engine takes every one and its relay
    /// mints handle 77 unless a test says otherwise.
    struct HandOverBench {
        shell: DesktopShell,
        compositor: Compositor,
        windows: SessionWindows,
        picker: RecordingSlot,
        menu: MenuChain,
        bar: RecordingBar,
        desk: RecordingDesk,
        relay: WiredRelay,
        seat_held: bool,
        gallery: RecordingGallery,
        clipboard: crate::clipboard::NoClipboard,
        documents: crate::documents::NoDocuments,
        riscos: RecordingRiscOs,
        manifests: crate::apps::BundleIndex,
    }

    /// A registry host that claims RISC OS applications for
    /// [`HAND_OVER_BUNDLE`] where a test says so, recording every launch and
    /// the descriptor it runs, and how often a handler was asked for.
    #[derive(Default)]
    struct RecordingRiscOs {
        handler: Option<crate::riscos::Handler>,
        file_surface: bool,
        handler_app: bool,
        /// The installed programs are not known yet.
        unready: bool,
        asked: core::cell::Cell<usize>,
        registry: crate::riscos::Registry,
        launches: alloc::vec::Vec<(LaunchAsk, u32)>,
    }

    impl RiscOsHost for RecordingRiscOs {
        fn ready(&self) -> bool {
            !self.unready
        }

        fn handler(&self, bundle: &str) -> Option<crate::riscos::Handler> {
            self.asked.set(self.asked.get() + 1);
            self.handler
                .clone()
                .filter(|_| bundle == HAND_OVER_BUNDLE && !self.unready)
        }

        fn is_file_surface(&self, _app: &AttestedApp) -> bool {
            self.file_surface
        }

        fn is_handler_app(&self, _app: &AttestedApp) -> bool {
            self.handler_app
        }

        fn home(&self) -> Option<&str> {
            Some("/Users/ada")
        }

        fn registry(&mut self) -> &mut crate::riscos::Registry {
            &mut self.registry
        }

        fn launch(&mut self, ask: LaunchAsk, fd: u32) {
            self.launches.push((ask, fd));
        }
    }

    impl HandOverBench {
        fn new() -> Self {
            let (shell, compositor) = desktop();
            Self {
                shell,
                compositor,
                windows: SessionWindows::new(),
                picker: RecordingSlot::default(),
                menu: MenuChain::new(),
                bar: RecordingBar::default(),
                desk: RecordingDesk {
                    takes: true,
                    ..RecordingDesk::default()
                },
                relay: WiredRelay {
                    mints: Some(77),
                    ..WiredRelay::default()
                },
                seat_held: false,
                gallery: RecordingGallery::default(),
                clipboard: crate::clipboard::NoClipboard,
                documents: crate::documents::NoDocuments,
                riscos: RecordingRiscOs::default(),
                manifests: crate::apps::BundleIndex::new(),
            }
        }

        /// The same, with [`resident`] running the bundle.
        fn with_resident() -> Self {
            let mut bench = Self::new();
            bench
                .bar
                .residents
                .push((String::from(HAND_OVER_BUNDLE), resident()));
            bench
        }

        /// The host alone.
        fn host(&mut self) -> ShellWindowHost<'_> {
            self.host_and_desk().0
        }

        /// The host, beside the desk it hands over through.
        fn host_and_desk(&mut self) -> (ShellWindowHost<'_>, &mut RecordingDesk) {
            let host = ShellWindowHost {
                shell: &mut self.shell,
                compositor: &mut self.compositor,
                windows: &mut self.windows,
                picker: &mut self.picker,
                apps: &mut self.bar,
                menu: &mut self.menu,
                seat_held: self.seat_held,
                screensaver: None,
                relay: &mut self.relay,
                wallpapers: &mut self.gallery,
                cursor_sets: &[],
                clipboard: &mut self.clipboard,
                authorise: None,
                documents: &mut self.documents,
                riscos: &mut self.riscos,
                manifests: &self.manifests,
            };
            (host, &mut self.desk)
        }

        /// Ask the session to hand `target` over for [`caller`], the kernel
        /// attesting the application it runs.
        fn ask(&mut self, target: &HandOverTarget) -> Result<HandOverOutcome, Errno> {
            let run_path = alloc::format!("{HAND_OVER_BUNDLE}/Run");
            let attested = caller_app();
            let (mut host, desk) = self.host_and_desk();
            host.hand_over_requested(desk, (caller(), Some(&attested)), &run_path, target)
        }

        /// The caller drops a file on [`resident`]'s window 5.
        fn drop_placed(&mut self) -> Result<(), Errno> {
            let name = tairix_abi::window_ipc::DocumentName::new("disc.ssd").expect("a name");
            let placement = tairix_window::Placement {
                window_id: 5,
                x: 3,
                y: 4,
            };
            let file = PlacedFile {
                name: &name,
                grant: core::num::NonZeroU64::new(31).expect("a handle"),
            };
            let (mut host, desk) = self.host_and_desk();
            host.place_dropped(desk, caller(), Ok((resident(), placement)), file)
        }

        /// Open and show window `id` for `owner`, which takes the keyboard.
        fn open(&mut self, owner: ProcId, id: u64) {
            let m = mode(4, 4, DisplayFormat::Rgba8888);
            let mut host = self.host();
            host.window_opened(owner, id, &m, "open", WindowSizing::default())
                .expect("opens");
            host.window_presented(id, &m, &[0u8; 4 * 4 * 4], &whole(&m))
                .expect("presents");
        }

        /// The user presses a key in window `id`.
        fn work_in(&mut self, id: u64) {
            self.windows.note_delivered(&WindowEvent::Key {
                window_id: id,
                key: KeyInput::Pressed {
                    key: Some(tairix_abi::input::KeyValue::Char('a')),
                    modifiers: tairix_abi::input::Modifiers::default(),
                    physical: tairix_abi::input::PhysicalKey::A,
                },
            });
        }
    }

    /// A guest desktop's windows 9 and 10, apart, and the icon bar with a
    /// guest's slot and then an application's own.
    fn bench_with_slots() -> (HandOverBench, [AppGroup; 2]) {
        let mut bench = HandOverBench::new();
        for (id, at) in [(9, Point::new(60, 60)), (10, Point::new(200, 120))] {
            bench.open(caller(), id);
            let wm = bench.windows.wm_id(id).expect("open");
            assert!(bench.compositor.move_window(wm, at));
        }
        let shown = [0, 1].map(|index| {
            tairix_taskbar::AppSlot::new(
                crate::tests::slot_owner(index),
                "Guest",
                tairix_icon::IconKind::AppBundle,
            )
        });
        bench.shell.set_apps(&mut bench.compositor, shown.into());
        let groups = [Some(5), None].map(|hosted| AppGroup {
            owner: caller(),
            hosted,
            bundle: None,
            windows: alloc::vec::Vec::new(),
        });
        (bench, groups)
    }

    /// The pointer of a press a guest's drag is carried from is told past its
    /// window's edges, with what of an application's lies under it there: a
    /// window's own content, no window's frame nor one something holds, and a
    /// guest's slot on the bar, never an application's own.
    #[test]
    fn a_guest_s_drag_tells_where_its_pointer_is_and_what_lies_under_it() {
        use crate::tests::{app_slot_point, moved, PRIMARY_PRESS};
        use tairix_abi::window_ipc::{DragArea, DragFollow, DragSpot};
        let (mut bench, strip) = bench_with_slots();
        let client = |bench: &HandOverBench, id| {
            let wm = bench.windows.wm_id(id).expect("open");
            bench.compositor.window_client_rect(wm).expect("shown")
        };
        let (source, other) = (client(&bench, 9), client(&bench, 10));
        let wm = bench.windows.wm_id(9).expect("open");
        let pointed = |bench: &mut HandOverBench, at: Point| {
            let _ = bench
                .shell
                .handle(moved(at.x, at.y), &mut bench.compositor, 0);
            bench.shell.settle(&mut bench.compositor);
        };
        let told = |bench: &HandOverBench| {
            let mut found = None;
            let event = bench
                .windows
                .pointer_event(
                    (&bench.shell, &bench.compositor, &strip),
                    (wm, Point::new(1, 2)),
                    (PointerAction::Moved, 33),
                    |from, under| {
                        assert_eq!(from, 9, "asked for the window it began in");
                        found = Some(under);
                        HostedDragOver::Slot(77)
                    },
                )
                .expect("an application's window");
            (event, found)
        };
        pointed(&mut bench, source.origin);
        let _ = bench.shell.handle(PRIMARY_PRESS, &mut bench.compositor, 0);
        let modifiers = tairix_abi::input::Modifiers::default();
        assert_eq!(
            told(&bench),
            (
                WindowEvent::Pointer {
                    window_id: 9,
                    x: 1,
                    y: 2,
                    action: PointerAction::Moved,
                    modifiers,
                    at_ns: 33,
                },
                None
            ),
            "an ordinary press's within its client"
        );
        let drag = HostedDrag {
            window_id: 9,
            from: DragSpot::default(),
            corners: [DragSpot::default(); 2],
            follow: DragFollow::Both,
            bounds: DragArea::EVERYWHERE,
            look: HostedDragLook::Unseen,
        };
        bench
            .host()
            .hosted_drag_requested(&drag, &[])
            .expect("carried");
        let frame = Point::new(other.left() + 1, other.top() - 2);
        let on_bar = [0, 1].map(|index| app_slot_point(&bench.shell, index));
        for (at, under) in [
            (source.origin, UnderDrag::Window(9)),
            (other.origin, UnderDrag::Window(10)),
            (frame, UnderDrag::Nothing),
            (Point::new(3, 3), UnderDrag::Nothing),
            (on_bar[0], UnderDrag::Slot(caller(), 5)),
            (on_bar[1], UnderDrag::Nothing),
        ] {
            pointed(&mut bench, at);
            let spot = DragSpot {
                x: at.x - source.left(),
                y: at.y - source.top(),
            };
            let event = WindowEvent::HostedDrag {
                window_id: 9,
                at: spot,
                over: HostedDragOver::Slot(77),
                action: PointerAction::Moved,
                modifiers,
            };
            assert_eq!(told(&bench), (event, Some(under)), "at {at:?}");
        }
        let held = bench.windows.wm_id(10).expect("open");
        bench.windows.holds.take(held, wm);
        pointed(&mut bench, other.origin);
        assert_eq!(told(&bench).1, Some(UnderDrag::Nothing), "a held window");

        assert_eq!(bench.host().hosted_drag_dropped(10), Err(Errno::NotFound));
        assert_eq!(bench.host().hosted_drag_dropped(9), Ok(()));
        assert!(matches!(told(&bench), (WindowEvent::Pointer { .. }, None)));
        assert_eq!(bench.host().hosted_drag_dropped(9), Err(Errno::NotFound));
    }

    /// A drag's picture is decoded as a guest slot's is, and one a press no
    /// longer held cannot carry, or of a window gone, is refused.
    #[test]
    fn a_guest_s_drag_s_picture_is_decoded_and_its_window_must_hold_the_press() {
        use crate::tests::{moved, PRIMARY_PRESS, PRIMARY_RELEASE};
        use tairix_abi::window_ipc::{DragArea, DragFollow, DragSpot};
        let mut bench = HandOverBench::new();
        bench.open(caller(), 9);
        let wm = bench.windows.wm_id(9).expect("open");
        let client = bench.compositor.window_client_rect(wm).expect("shown");
        let _ = bench
            .shell
            .handle(moved(client.left(), client.top()), &mut bench.compositor, 0);
        let _ = bench.shell.handle(PRIMARY_PRESS, &mut bench.compositor, 0);
        let drag = |window_id| HostedDrag {
            window_id,
            from: DragSpot::default(),
            corners: [DragSpot::default(), DragSpot { x: 2, y: 1 }],
            follow: DragFollow::Both,
            bounds: DragArea::EVERYWHERE,
            look: HostedDragLook::Picture(HostedPicture {
                shm_handle: 7,
                width_px: 2,
                height_px: 1,
                stride_bytes: 8,
                format: DisplayFormat::Bgra8888,
            }),
        };
        let pixels = [0, 0, 255, 128, 9, 9, 9, 255];
        assert_eq!(
            bench.host().hosted_drag_requested(&drag(10), &pixels),
            Err(Errno::NotFound)
        );
        let before = bench.compositor.window_count();
        assert!(
            bench
                .host()
                .hosted_drag_requested(&drag(9), &pixels[..4])
                .is_err(),
            "short of its rows"
        );
        assert_eq!(bench.compositor.window_count(), before);
        assert_eq!(
            bench.host().hosted_drag_requested(&drag(9), &pixels),
            Ok(())
        );
        let (front, _) = bench.compositor.stacking().next_back().expect("a window");
        let picture = bench.compositor.window(front);
        assert_eq!(
            picture.and_then(|picture| picture.content_pixel(0, 0)),
            Some(Pixel {
                r: 128,
                g: 0,
                b: 0,
                a: 128
            }),
            "no colour past its alpha"
        );
        let _ = bench
            .shell
            .handle(PRIMARY_RELEASE, &mut bench.compositor, 0);
        assert_eq!(
            bench.host().hosted_drag_requested(&drag(9), &pixels),
            Err(Errno::PermissionDenied)
        );
    }

    /// Apps hear the keyboard move the way it moved, lost before gained, and
    /// hear nothing when it did not: a window raised from its slot takes it
    /// from the one that had it, a press on the desktop takes it from all.
    #[test]
    fn the_keyboard_is_reported_lost_before_it_is_gained() {
        let focus = |window_id, focused| WindowEvent::Focus { window_id, focused };
        let reports = |told, now| super::focus_reports(told, now).collect::<Vec<_>>();
        assert_eq!(reports(Some(1), Some(2)), [focus(1, false), focus(2, true)]);
        assert_eq!(reports(None, Some(2)), [focus(2, true)]);
        assert_eq!(reports(Some(1), None), [focus(1, false)]);
        assert!(reports(Some(3), Some(3)).is_empty());
        assert!(reports(None, None).is_empty());
    }

    /// With no gesture's activation to spend, a hand-over lends the instance
    /// it reaches one raise only while the user is working in one of the
    /// caller's windows and nothing holds the seat: one from a window that has
    /// the keyboard but nothing from the user, or from an application with no
    /// window at all, still reaches the instance but brings nothing forward.
    #[test]
    fn a_hand_over_lends_a_raise_only_from_the_window_the_user_works_in() {
        let mut bench = HandOverBench::with_resident();
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.open(caller(), 9);
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.work_in(9);
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.seat_held = true;
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        assert_eq!(
            bench.desk.activations,
            [
                Activation::Withheld,
                Activation::Withheld,
                Activation::Granted { focus: Some(9) },
                Activation::Withheld,
            ]
        );
        assert_eq!(bench.desk.handed.len(), 4, "every document still arrived");
    }

    /// A file dropped from a window the user works in brings forward the
    /// window it is placed in, as a launch would; dropped from one they do
    /// not, or over a held seat, it is still placed.
    #[test]
    fn a_placed_drop_lends_a_raise_from_the_window_dragged_from() {
        let mut bench = HandOverBench::with_resident();
        bench.open(caller(), 9);
        assert_eq!(bench.drop_placed(), Ok(()));
        bench.work_in(9);
        assert_eq!(bench.drop_placed(), Ok(()));
        bench.seat_held = true;
        assert_eq!(bench.drop_placed(), Ok(()));
        assert_eq!(
            bench.desk.activations,
            [
                Activation::Withheld,
                Activation::Granted { focus: Some(9) },
                Activation::Withheld,
            ]
        );
    }

    /// A hand-over spends the activation a gesture at its caller minted, so a
    /// row chosen on the caller's icon-bar menu brings forward what it hands
    /// over to: once, only while the keyboard is where the gesture found it,
    /// and never over a held seat.
    #[test]
    fn a_hand_over_spends_the_activation_a_gesture_at_its_caller_minted() {
        let mut bench = HandOverBench::with_resident();
        bench.open(resident(), 5);
        let focus = Some(5);
        bench.desk.unspent = Some((caller(), focus));
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        assert_eq!(bench.desk.unspent, None, "spent by its first use");
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.desk.unspent = Some((caller(), None));
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.desk.unspent = Some((resident(), focus));
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        bench.desk.unspent = Some((caller(), focus));
        bench.seat_held = true;
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        assert_eq!(
            bench.desk.unspent,
            Some((caller(), focus)),
            "a held seat spends nothing"
        );
        assert_eq!(
            bench.desk.activations,
            [
                Activation::Granted { focus },
                Activation::Withheld,
                Activation::Withheld,
                Activation::Withheld,
                Activation::Withheld,
            ]
        );
    }

    /// An instance reachable only by raising its window is reached, not
    /// raised, when the hand-over may bring nothing forward: the caller is
    /// told it is running rather than starting a second one.
    #[test]
    fn a_withheld_hand_over_reaches_a_windowed_instance_without_raising_it() {
        let mut bench = HandOverBench::with_resident();
        bench.open(resident(), 5);
        bench.open(caller(), 9);
        bench.desk.recent.push((resident(), 5));
        assert_eq!(
            bench.ask(&HandOverTarget::Bare),
            Ok(HandOverOutcome::Reached)
        );
        assert_eq!(
            bench.host().focused_window(),
            Some(9),
            "nothing came forward"
        );
        bench.work_in(9);
        assert_eq!(
            bench.ask(&HandOverTarget::Bare),
            Ok(HandOverOutcome::Reached)
        );
        assert_eq!(bench.host().focused_window(), Some(5));
    }

    /// With no resident instance nothing is relayed or queued, so the caller
    /// launches the bundle itself — and the grant it sent is consumed.
    #[test]
    fn a_hand_over_with_nothing_running_delegates_nothing_and_consumes_the_grant() {
        let mut bench = HandOverBench::new();
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::NotRunning));
        assert!(bench.relay.relayed.is_empty(), "nothing was delegated");
        assert!(bench.desk.handed.is_empty());
        assert_eq!(
            bench.relay.declined,
            [(31, caller())],
            "the grant sent to the session was left pending in its table, or \
             was consumed as somebody else's"
        );
    }

    /// The document is relayed to the resident and queued under the handle
    /// the relay minted — never the one the caller sent, which was minted to
    /// the session.
    #[test]
    fn a_hand_over_relays_a_document_to_the_resident_instance() {
        let mut bench = HandOverBench::with_resident();
        assert_eq!(bench.ask(&holiday()), Ok(HandOverOutcome::Reached));
        assert_eq!(
            bench.relay.relayed,
            [(
                DocumentAuthority::Delegated {
                    grant: 31,
                    from: caller()
                },
                true,
                resident()
            )],
            "the grant is redeemed only as the asking process's own, and handed on as writable as it came"
        );
        assert!(
            bench.relay.declined.is_empty(),
            "a relayed grant is the instance's"
        );
        assert_eq!(
            bench.desk.handed,
            [(
                resident(),
                OpenEntry::Document {
                    name: DocumentName::new("holiday.png").expect("a name"),
                    grant: 77,
                    writable: true,
                }
            )]
        );
    }

    /// A relay the kernel refused, or an instance the engine cannot hand
    /// anything to, leaves nothing delegated and nothing queued, so the caller
    /// launches instead of the document silently vanishing.
    #[test]
    fn a_hand_over_nothing_takes_delegates_nothing() {
        let mut refused = HandOverBench::with_resident();
        refused.relay.mints = None;
        assert_eq!(refused.ask(&holiday()), Ok(HandOverOutcome::NotRunning));
        assert_eq!(
            refused.relay.relayed.len(),
            1,
            "the relay was asked, and refused"
        );
        assert!(
            refused.desk.handed.is_empty(),
            "a refused relay queues nothing"
        );

        // A delegation minted for an instance the engine then refused could
        // not be taken back, so none is minted.
        let mut unreachable = HandOverBench::with_resident();
        unreachable.desk.takes = false;
        assert_eq!(unreachable.ask(&holiday()), Ok(HandOverOutcome::NotRunning));
        assert!(
            unreachable.relay.relayed.is_empty(),
            "nothing was minted for it"
        );
        assert_eq!(
            unreachable.relay.declined,
            [(31, caller())],
            "the caller's grant is consumed"
        );
    }

    /// A RISC OS application folder.
    fn edit_folder() -> HandOverTarget {
        HandOverTarget::Application(HandOverApplication {
            name: tairix_abi::window_ipc::ApplicationName::new("!Edit").expect("a valid name"),
            grant: core::num::NonZeroU64::new(31).expect("a handle"),
            writable: true,
        })
    }

    /// The application the kernel attests [`caller`] runs.
    fn caller_app() -> AttestedApp {
        AttestedApp::new(
            "os.tairix.caller",
            tairix_abi::PublisherId::from_raw([3; 32]),
        )
        .expect("an identity")
    }

    /// Counts the refusals of what only a host may ask for it records, by
    /// the event each is recorded under: an attached window, a slot, a menu,
    /// a window's place, a guest's drag.
    struct HostedAudit([core::sync::atomic::AtomicUsize; 5]);

    impl tairix_log::Sink for HostedAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            let kinds = [
                (ATTACHED_REFUSED, ATTACHED_REFUSED_MESSAGE),
                (HOSTED_SLOT_REFUSED, HOSTED_SLOT_REFUSED_MESSAGE),
                (HOSTED_MENU_REFUSED, HOSTED_MENU_REFUSED_MESSAGE),
                (PLACEMENT_REFUSED, PLACEMENT_REFUSED_MESSAGE),
                (HOSTED_DRAG_REFUSED, HOSTED_DRAG_REFUSED_MESSAGE),
            ];
            if let Some(kind) = kinds
                .iter()
                .position(|&kind| kind == (event.id, event.message))
            {
                self.0[kind].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Record in `manifests` the bundle the caller runs, its signed manifest
    /// declaring it hosts a foreign desktop when `hosts`.
    fn install_caller(manifests: &mut crate::apps::BundleIndex, hosts: bool) {
        let mut header = tairix_abi::manifest_header("os.tairix.caller", "Caller");
        if hosts {
            header.flags |= tairix_abi::APPINFO_FLAG_HOSTS_DESKTOP;
        }
        manifests.record(&caller_app(), 0, "/System/Applications/Caller.app", &header);
    }

    /// A chain hung from a host's guest slot ends in the slot's *Info*: the
    /// host's attested manifest naming the guest, never a sheet the guest's
    /// rows could state. A host the session cannot attest, or a slot it does
    /// not present, hangs no chain.
    #[test]
    fn a_slot_s_chain_ends_in_its_host_s_information_naming_the_guest() {
        let mut bench = HandOverBench::new();
        let mut menu = AppMenu::titled(AppMenuLabel::new("SciCalc").expect("a title"));
        menu.push(AppMenuRow::Item(AppMenuItem::unstated(
            AppMenuItemId::new(1).expect("an id"),
            AppMenuLabel::new("Quit").expect("a label"),
        )))
        .expect("room");
        let owner = MenuOwner::Slot(5);
        assert_eq!(
            bench.host().app_menu_model(caller(), owner, &menu).err(),
            Some(Errno::NotFound),
            "no host attested"
        );
        bench.bar.attested = Some(("TAIRiX Bridge", "/System/Applications/TAIRiXBridge.app"));
        assert_eq!(
            bench.host().app_menu_model(caller(), owner, &menu).err(),
            Some(Errno::NotFound),
            "a slot not presented"
        );
        bench.bar.labels.push((caller(), 5, "SciCalc"));
        let model = bench
            .host()
            .app_menu_model(caller(), owner, &menu)
            .expect("a model");
        let rows = model.rows();
        assert_eq!(rows.len(), 2, "the guest's row, then the slot's own");
        let tairix_controls::ChainChild::Info(sheet) = rows[1].child() else {
            panic!("the slot's information last");
        };
        assert_eq!(sheet.name(), "TAIRiX Bridge");
        assert_eq!(
            sheet.facts().facts(),
            [tairix_controls::Fact::new("Hosting", "SciCalc")]
        );
    }

    /// Only an application whose installed, signed manifest declares it hosts a
    /// foreign desktop opens attached windows or places its own: one the
    /// session has read no manifest for, one whose manifest says nothing of
    /// it, and one with no attested identity are refused and each refusal is
    /// on the audit trail.
    #[test]
    fn attached_windows_are_admitted_by_the_manifest_alone() {
        static AUDIT: HostedAudit =
            HostedAudit([const { core::sync::atomic::AtomicUsize::new(0) }; 5]);
        let refused = || {
            AUDIT
                .0
                .each_ref()
                .map(|count| count.load(core::sync::atomic::Ordering::Relaxed))
        };
        let mut bench = HandOverBench::new();
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        let app = caller_app();
        let attached = HostedAsk::AttachedWindow;
        assert_eq!(
            bench
                .host()
                .foreign_desktop_admitted(caller(), Some(&app), attached),
            Err(Errno::PermissionDenied),
            "a manifest not read"
        );
        install_caller(&mut bench.manifests, false);
        assert_eq!(
            bench
                .host()
                .foreign_desktop_admitted(caller(), Some(&app), attached),
            Err(Errno::PermissionDenied),
            "a manifest declaring nothing"
        );
        assert_eq!(
            bench
                .host()
                .foreign_desktop_admitted(caller(), None, attached),
            Err(Errno::PermissionDenied),
            "no attested application"
        );
        assert_eq!(refused(), [3, 0, 0, 0, 0]);
        for asked in [
            HostedAsk::Slot,
            HostedAsk::Menu,
            HostedAsk::Placement,
            HostedAsk::Drag,
        ] {
            assert_eq!(
                bench
                    .host()
                    .foreign_desktop_admitted(caller(), Some(&app), asked),
                Err(Errno::PermissionDenied)
            );
        }
        assert_eq!(
            refused(),
            [3, 1, 1, 1, 1],
            "each recorded as what it asked for"
        );
        install_caller(&mut bench.manifests, true);
        for asked in [
            attached,
            HostedAsk::Slot,
            HostedAsk::Menu,
            HostedAsk::Placement,
            HostedAsk::Drag,
        ] {
            assert_eq!(
                bench
                    .host()
                    .foreign_desktop_admitted(caller(), Some(&app), asked),
                Ok(())
            );
        }
        assert_eq!(refused(), [3, 1, 1, 1, 1], "an admission is not a refusal");
    }

    /// A guest slot's picture goes through the one decode a client's pixels
    /// go through, so a colour past its alpha is held to it.
    #[test]
    fn a_guest_slots_picture_is_decoded_premultiplied() {
        let mut bench = HandOverBench::new();
        let slot = HostedSlot {
            slot_id: 5,
            event_endpoint: 0x900d,
            label: tairix_abi::window_ipc::WindowTitle::new("SciCalc").expect("a label"),
            picture: tairix_abi::window_ipc::HostedPicture {
                shm_handle: 7,
                width_px: 2,
                height_px: 1,
                stride_bytes: 8,
                format: DisplayFormat::Bgra8888,
            },
            place: 0,
            revision: 1,
        };
        let pixels = [0x10, 0x20, 0xFF, 0x80, 0xFF, 0xFF, 0xFF, 0xFF];
        bench
            .host()
            .hosted_slot_declared(caller(), &slot, &pixels)
            .expect("presented");
        let (_, slot_id, picture) = &bench.bar.hosted[0];
        assert_eq!(*slot_id, 5);
        let [first, second] = [picture.pixels()[0], picture.pixels()[1]];
        assert_eq!(
            (first.r, first.g, first.b, first.a),
            (0x80, 0x20, 0x10, 0x80),
            "red held to its alpha"
        );
        assert_eq!((second.r, second.a), (0xFF, 0xFF));
        assert_eq!(
            bench
                .host()
                .hosted_slot_declared(caller(), &slot, &pixels[..4]),
            Err(Errno::OutOfRange),
            "rows short of the picture, refused by the decode"
        );
    }

    /// An attached window opens with its client at its offset from its
    /// parent's, framed with the rim alone when asked, off the taskbar; its
    /// owner places it; and whatever holds its parent holds it.
    #[test]
    fn an_attached_window_opens_at_its_offset_is_placed_by_its_owner_and_is_held_with_its_parent() {
        let mut bench = HandOverBench::new();
        bench.open(caller(), 1);
        let m = mode(8, 4, DisplayFormat::Rgba8888);
        let spec = attached_spec(AttachedOn::Window(1), &m, (-3, -9));
        let spec = tairix_window::AttachedSpec {
            framed: true,
            ..spec
        };
        let tasks = bench.shell.session().taskbar().tasks().len();
        assert_eq!(bench.host().attached_opened(caller(), 2, &spec), Ok(()));
        let host = bench.host();
        let parent = host.windows.wm_id(1).expect("served");
        let pane = host.windows.wm_id(2).expect("served");
        let at = |host: &ShellWindowHost<'_>, wm| {
            host.compositor
                .window_client_rect(wm)
                .expect("a window")
                .origin
        };
        let client = at(&host, parent);
        assert_eq!(at(&host, pane), Point::new(client.x - 3, client.y - 9));
        assert!(host
            .compositor
            .window_frame(pane)
            .is_some_and(|frame| !frame.titled()));
        assert_eq!(
            host.shell.session().taskbar().tasks().len(),
            tasks,
            "off the taskbar"
        );
        let mut host = bench.host();
        assert_eq!(host.attached_placed(2, 6, 7), Ok(()));
        assert_eq!(at(&host, pane), Point::new(client.x + 6, client.y + 7));
        assert_eq!(host.attached_placed(1, 0, 0), Err(Errno::NotSupported));
        assert_eq!(host.window_retitled(2, "pane"), Err(Errno::NotSupported));
        assert_eq!(host.windows.holder_of(pane), None);
        bench.open(caller(), 3);
        let host = bench.host();
        let holder = host.windows.wm_id(3).expect("served");
        host.windows.holds.take(parent, holder);
        assert_eq!(
            host.windows.holder_of(pane),
            Some(holder),
            "held as the window it is part of"
        );
    }

    /// A borderless window attached to `on`, `offset` from there.
    fn attached_spec(
        on: AttachedOn,
        surface: &DisplayMode,
        offset: (i32, i32),
    ) -> tairix_window::AttachedSpec {
        tairix_window::AttachedSpec {
            on,
            shm_handle: 0,
            event_endpoint: 0,
            frame_count: 1,
            surface: *surface,
            offset_x: offset.0,
            offset_y: offset.1,
            framed: false,
        }
    }

    /// A bench with window 1 of its own over window 2, attached to the desktop
    /// at `offset` on the work area, which has presented a frame opaque in
    /// its left half.
    fn on_desktop_bench(offset: (i32, i32)) -> HandOverBench {
        let mut bench = HandOverBench::new();
        bench.open(caller(), 1);
        let m = mode(8, 4, DisplayFormat::Rgba8888);
        let spec = attached_spec(AttachedOn::Desktop, &m, offset);
        assert_eq!(bench.host().attached_opened(caller(), 2, &spec), Ok(()));
        let wm = bench.windows.wm_id(2).expect("served");
        let blank = bench.compositor.window(wm).expect("open").content();
        let blank = blank.expect("its own pixels").pixels();
        assert!(blank.iter().all(|&pixel| pixel == Pixel::TRANSPARENT));
        present_half(&mut bench);
        bench
    }

    /// Window 2 of [`on_desktop_bench`] presents its frame again.
    fn present_half(bench: &mut HandOverBench) {
        let m = mode(8, 4, DisplayFormat::Rgba8888);
        let row = [[0xFFu8; 16], [0; 16]].concat();
        let frame = row.repeat(4);
        let presented = bench.host().window_presented(2, &m, &frame, &whole(&m));
        assert_eq!(presented, Ok(()));
    }

    /// Where window 2 of [`on_desktop_bench`] stands on the work area.
    fn on_desktop_at(bench: &HandOverBench) -> (i32, i32) {
        let wm = bench.windows.wm_id(2).expect("served");
        let work_area = bench.shell.work_area(&bench.compositor);
        let client = bench.compositor.window_client_rect(wm).expect("a window");
        (
            client.left() - work_area.left(),
            client.top() - work_area.top(),
        )
    }

    /// A window attached to the desktop stands behind every window, however
    /// it is raised or pressed; it is not on the taskbar, takes the pointer
    /// only where it drew, and never the keyboard.
    #[test]
    fn a_window_on_the_desktop_stands_behind_every_window_and_is_only_what_it_draws() {
        let mut bench = on_desktop_bench((40, 30));
        assert_eq!(on_desktop_at(&bench), (40, 30));
        let own = bench.windows.wm_id(1).expect("served");
        let duck = bench.windows.wm_id(2).expect("served");
        assert_eq!(
            bench.compositor.stacking().next().map(|(id, _)| id),
            Some(duck)
        );
        assert!(!bench.compositor.is_focusable(duck));
        assert_eq!(bench.shell.session().taskbar().tasks().len(), 1, "window 1");
        let work_area = bench.shell.work_area(&bench.compositor);
        let at = |x: i32| {
            Point::new(
                work_area.left().saturating_add(x),
                work_area.top().saturating_add(31),
            )
        };
        let pressed = |bench: &HandOverBench, x| bench.compositor.window_at(at(x));
        bench.compositor.move_window(own, Point::new(300, 200));
        assert_eq!(pressed(&bench, 41), Some(duck));
        assert_eq!(pressed(&bench, 46), None, "where it drew nothing");
        bench.compositor.move_window(own, at(41));
        assert_eq!(pressed(&bench, 41), Some(own), "in front of it");
        let mut host = bench.host();
        assert_eq!(host.window_retitled(2, "duck"), Err(Errno::NotSupported));
        assert_eq!(
            host.windows.top_level().collect::<alloc::vec::Vec<_>>(),
            [1, 2],
            "asked to close with the application's others"
        );
        host.window_closed(2);
        assert!(bench.compositor.window(duck).is_none());
    }

    /// It goes where its owner has it with the next frame it presents, not
    /// before; and stays at its place on the work area as the screen changes.
    #[test]
    fn a_window_on_the_desktop_moves_with_its_next_frame_and_keeps_its_place_on_the_work_area() {
        let mut bench = on_desktop_bench((40, 30));
        assert_eq!(bench.host().attached_placed(2, 44, -2), Ok(()));
        assert_eq!(on_desktop_at(&bench), (40, 30), "nothing drawn there yet");
        present_half(&mut bench);
        assert_eq!(on_desktop_at(&bench), (44, -2), "partly off it, as asked");
        let work_area = bench.shell.work_area(&bench.compositor);
        let smaller = Rect::new(10, 20, work_area.width / 2, work_area.height / 2);
        bench.windows.refit(&mut bench.compositor, smaller);
        let duck = bench.windows.wm_id(2).expect("served");
        let client = bench.compositor.window_client_rect(duck);
        assert_eq!(client.map(|client| client.origin), Some(Point::new(54, 18)));
    }

    /// The bar stands on its edge outside the work area, where a changed screen
    /// has just laid it, and fitting the programs' windows onto that area leaves
    /// it there.
    #[test]
    fn fitting_the_windows_to_the_screen_leaves_the_bar_on_its_edge() {
        let (mut shell, mut compositor) = desktop();
        shell.present(&mut compositor);
        let bar = shell.presenter().bar_window().expect("presented");
        let bounds = |c: &Compositor| c.window(bar).expect("shown").bounds();
        let laid = bounds(&compositor);
        let work_area = shell.work_area(&compositor);
        assert!(laid.top() >= work_area.bottom(), "{laid:?} {work_area:?}");
        SessionWindows::new().refit(&mut compositor, work_area);
        assert_eq!(bounds(&compositor), laid);
    }

    /// Counts the RISC OS refusals it records.
    struct RiscOsAudit(core::sync::atomic::AtomicUsize);

    impl tairix_log::Sink for RiscOsAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            if event.id == crate::riscos::RISCOS_REQUEST_REFUSED {
                self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// The bench claiming RISC OS applications for its bundle, whose
    /// documents folder is `RISC OS`, its relay redeeming descriptor 12 and
    /// telling `path` for it.
    fn riscos_bench(path: &'static str) -> HandOverBench {
        let mut bench = HandOverBench::new();
        bench.riscos.handler = Some(crate::riscos::Handler {
            bundle: String::from(HAND_OVER_BUNDLE),
            documents: Some(String::from("RISC OS")),
        });
        bench.relay.redeems = Some(12);
        bench.relay.location = Some(path);
        let registry = &mut bench.riscos.registry;
        assert!(registry.memory.next_load(0));
        registry
            .memory
            .loaded(0, Some(crate::riscos::KeptApplications::default()));
        bench
    }

    /// A folder the file surface hands to the bundle claiming RISC OS
    /// applications is redeemed into the session's own descriptor, registered
    /// where it is, and accepted with the user's resources outside the
    /// bundle's documents folder to boot first; with none running the session
    /// starts one.
    #[test]
    fn a_risc_os_application_is_accepted_with_the_resources_kept_outside_the_documents_folder() {
        let mut bench = riscos_bench("/Storage/Pen/!Edit");
        bench.riscos.file_surface = true;
        for (path, resource) in [
            ("/Users/ada/Home/Apps/!Fonts", true),
            (
                "/Users/ada/Home/Documents/RISC OS/!Boot/Resources/!System",
                true,
            ),
            ("/Users/ada/Home/Apps/!Draw", false),
        ] {
            let registry = &mut bench.riscos.registry;
            let key = registry.seen(path, true).expect("seen").key;
            registry.read(
                key,
                crate::riscos::BootFound::Claims(tairix_icon::riscos::BootClaims {
                    filetypes: Vec::new(),
                    resource,
                }),
            );
        }
        assert_eq!(bench.ask(&edit_folder()), Ok(HandOverOutcome::Started));
        assert!(
            bench.relay.declined.is_empty(),
            "the grant is the session's"
        );
        assert_eq!(bench.relay.pathed, [12], "its place told by its descriptor");
        let [(ask, fd)] = bench.riscos.launches.as_slice() else {
            panic!("one launch: {:?}", bench.riscos.launches);
        };
        assert_eq!(*fd, 12, "what it runs held by the session's descriptor");
        assert_eq!(ask.running, None);
        assert_eq!(
            ask.boots
                .iter()
                .map(|boot| (boot.path.as_str(), boot.writable))
                .collect::<Vec<_>>(),
            [("/Users/ada/Home/Apps/!Fonts", false)],
            "resources inside the documents folder are the session's own disc's"
        );
        let crate::riscos::RunTarget::Application { key, .. } = &ask.target else {
            panic!("an application: {:?}", ask.target);
        };
        assert_eq!(
            *key,
            bench.riscos.registry.key_of("/Storage/Pen/!Edit"),
            "launched, it is registered wherever it is"
        );

        let mut running = riscos_bench("/Users/ada/Home/Apps/!Edit");
        running
            .bar
            .residents
            .push((String::from(HAND_OVER_BUNDLE), resident()));
        assert_eq!(running.ask(&edit_folder()), Ok(HandOverOutcome::Reached));
        assert_eq!(running.riscos.launches[0].0.running, Some(resident()));
    }

    /// A document handed with a registered application names it by key; one
    /// the registry does not hold is refused, the redeemed document let go.
    #[test]
    fn a_registered_document_names_its_claimant_and_an_unknown_one_is_refused() {
        let mut bench = riscos_bench("/Users/ada/Home/Letter,fff");
        bench.riscos.file_surface = true;
        let key = bench
            .riscos
            .registry
            .seen("/Users/ada/Home/Apps/!Edit", true)
            .expect("seen")
            .key;
        let document = HandOverDocument {
            name: DocumentName::new("Letter,fff").expect("a name"),
            grant: core::num::NonZeroU64::new(31).expect("a handle"),
            writable: false,
        };
        let registered = |application| HandOverTarget::RegisteredDocument {
            document,
            application,
        };
        assert_eq!(bench.ask(&registered(key)), Ok(HandOverOutcome::Started));
        let boots = &bench.riscos.launches[0].0.boots;
        assert_eq!(boots.len(), 1);
        assert_eq!(boots[0].path, "/Users/ada/Home/Apps/!Edit");
        assert!(boots[0].writable, "a claimant runs with the document");
        assert!(
            bench.relay.pathed.is_empty(),
            "a document's place is not asked: it registers nothing"
        );

        let unknown = core::num::NonZeroU32::new(99).expect("a key");
        assert_eq!(bench.ask(&registered(unknown)), Err(Errno::NotFound));
        assert_eq!(bench.relay.closed, [12], "the redeemed document let go");
        assert_eq!(bench.riscos.launches.len(), 1);
    }

    /// The registry's keys are told the file surface alone, so a registered
    /// document from any other caller is refused before anything is redeemed:
    /// its grant consumed, nothing launched, and the refusal on the audit
    /// trail.
    #[test]
    fn a_registered_document_from_a_caller_not_the_file_surface_is_refused() {
        static AUDIT: RiscOsAudit = RiscOsAudit(core::sync::atomic::AtomicUsize::new(0));
        let mut bench = riscos_bench("/Users/ada/Home/Letter,fff");
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        let key = bench
            .riscos
            .registry
            .seen("/Users/ada/Home/Apps/!Edit", true)
            .expect("seen")
            .key;
        let registered = HandOverTarget::RegisteredDocument {
            document: HandOverDocument {
                name: DocumentName::new("Letter,fff").expect("a name"),
                grant: core::num::NonZeroU64::new(31).expect("a handle"),
                writable: false,
            },
            application: key,
        };
        assert_eq!(bench.ask(&registered), Err(Errno::PermissionDenied));
        assert_eq!(bench.relay.declined, [(31, caller())], "its grant consumed");
        assert!(bench.relay.pathed.is_empty() && bench.relay.closed.is_empty());
        assert!(bench.riscos.launches.is_empty(), "nothing launched");
        assert_eq!(AUDIT.0.load(core::sync::atomic::Ordering::Relaxed), 1);
    }

    /// A folder handed over as an application by a caller that is not the
    /// file surface runs, but is registered nowhere: no key to claim
    /// documents by, not seen, and the refusal to register it on the audit
    /// trail. The file surface's own is registered.
    #[test]
    fn a_risc_os_application_from_another_caller_runs_but_is_not_registered() {
        static AUDIT: RiscOsAudit = RiscOsAudit(core::sync::atomic::AtomicUsize::new(0));
        let planted = "/Users/ada/Home/Documents/Hostile/!Edit";
        let mut bench = riscos_bench(planted);
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        assert_eq!(bench.ask(&edit_folder()), Ok(HandOverOutcome::Started));
        let [(ask, _)] = bench.riscos.launches.as_slice() else {
            panic!("one launch: {:?}", bench.riscos.launches);
        };
        assert!(
            matches!(
                ask.target,
                crate::riscos::RunTarget::Application { key: None, .. }
            ),
            "{:?}",
            ask.target
        );
        let registry = &bench.riscos.registry;
        assert_eq!(registry.key_of(planted), None, "not registered");
        assert!(registry.memory.live().get(planted).is_none(), "nor kept");
        assert_eq!(AUDIT.0.load(core::sync::atomic::Ordering::Relaxed), 1);

        let mut files = riscos_bench(planted);
        files.riscos.file_surface = true;
        assert_eq!(files.ask(&edit_folder()), Ok(HandOverOutcome::Started));
        assert!(files.riscos.registry.key_of(planted).is_some());
    }

    /// A RISC OS launch before the registry's record is read is answered busy,
    /// its folder let go and nothing registered, so it is made again once what
    /// the user chose for it is known rather than run on the defaults.
    #[test]
    fn a_risc_os_launch_before_the_record_is_read_is_answered_busy() {
        let path = "/Users/ada/Home/Apps/!Edit";
        let mut bench = riscos_bench(path);
        bench.riscos.registry = crate::riscos::Registry::new();
        bench.riscos.file_surface = true;
        assert_eq!(bench.ask(&edit_folder()), Err(Errno::Busy));
        assert_eq!(bench.relay.closed, [12], "the folder redeemed let go");
        assert!(bench.riscos.launches.is_empty());
        assert_eq!(
            bench.riscos.registry.key_of(path),
            None,
            "nothing registered"
        );
    }

    /// Only the bundle claiming RISC OS applications runs one: a folder handed
    /// to any other is refused and its grant consumed.
    #[test]
    fn a_risc_os_application_handed_to_another_bundle_is_refused() {
        let mut bench = HandOverBench::with_resident();
        assert_eq!(bench.ask(&edit_folder()), Err(Errno::NotSupported));
        assert_eq!(bench.relay.declined, [(31, caller())]);
        assert!(bench.desk.handed.is_empty());
    }

    /// A folder handed over as a RISC OS application is taken only where the
    /// place the kernel tells it is at is called the name handed, and is an
    /// application's: anything else is refused, its descriptor let go, nothing
    /// registered, and the refusal on the audit trail.
    #[test]
    fn a_folder_handed_as_an_application_it_is_not_is_refused() {
        static AUDIT: RiscOsAudit = RiscOsAudit(core::sync::atomic::AtomicUsize::new(0));
        for path in ["/Users/ada/Home/Documents", "/Users/ada/Home/Apps/!Draw"] {
            let mut bench = riscos_bench(path);
            bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
            assert_eq!(bench.ask(&edit_folder()), Err(Errno::OutOfRange), "{path}");
            assert_eq!(bench.relay.closed, [12], "the folder redeemed let go");
            assert!(bench.riscos.launches.is_empty());
            assert_eq!(
                bench.riscos.registry.key_of(path),
                None,
                "nothing registered"
            );
        }
        assert_eq!(AUDIT.0.load(core::sync::atomic::Ordering::Relaxed), 2);
    }

    /// Until the installed programs are known no caller can be told the file
    /// surface or the handler, so each RISC OS request is answered busy, to be
    /// made again: a launch's grant consumed, a location read, and nothing
    /// refused as though it were not permitted.
    #[test]
    fn a_risc_os_request_before_the_programs_are_known_is_answered_busy() {
        static AUDIT: RiscOsAudit = RiscOsAudit(core::sync::atomic::AtomicUsize::new(0));
        let files = AttestedApp::new(
            "os.tairix.files",
            tairix_abi::PublisherId::from_raw([7; 32]),
        )
        .expect("an identity");
        let mut bench = riscos_bench("/Users/ada/Home/Apps/!Edit");
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        bench.riscos.unready = true;
        bench.riscos.file_surface = true;
        assert_eq!(bench.ask(&edit_folder()), Err(Errno::Busy));
        assert_eq!(bench.relay.declined, [(31, caller())], "its grant consumed");
        let mut found = [tairix_abi::window_ipc::RegisteredApplication::BLANK;
            tairix_abi::window_ipc::RISCOS_APPLICATIONS_MAX];
        let key = core::num::NonZeroU32::new(1).expect("a key");
        let mut host = bench.host();
        assert_eq!(
            host.riscos_application_seen(caller(), Some(&files), 5),
            Err(Errno::Busy)
        );
        assert_eq!(
            host.riscos_applications(
                Some(&files),
                tairix_abi::fs::Filetype::from_low_bits(0xFFF),
                &mut found,
            ),
            Err(Errno::Busy)
        );
        assert_eq!(
            host.remember_riscos_choices(
                Some(&files),
                key,
                tairix_abi::window_ipc::RiscOsChoicesChange::default()
            ),
            Err(Errno::Busy)
        );
        assert_eq!(bench.relay.located, [(5, caller())], "the location read");
        assert!(bench.riscos.launches.is_empty());
        assert_eq!(AUDIT.0.load(core::sync::atomic::Ordering::Relaxed), 0);
    }

    /// A bare or pane hand-over can be no RISC OS launch, so the installed
    /// programs are not asked of its bundle.
    #[test]
    fn a_bare_or_pane_hand_over_asks_nothing_of_the_installed_programs() {
        let mut bench = riscos_bench("/Users/ada/Home/Apps/!Edit");
        let pane = tairix_abi::window_ipc::PaneName::new("files").expect("a pane");
        let _ = bench.ask(&HandOverTarget::Bare);
        let _ = bench.ask(&HandOverTarget::Pane(pane));
        assert_eq!(bench.riscos.asked.get(), 0);
        let _ = bench.ask(&edit_folder());
        assert_eq!(bench.riscos.asked.get(), 1, "a folder asks");
    }

    /// The registry answers a file surface alone: a sighting registers an
    /// application by the place its location tells, and choices are kept for
    /// the file surface and the handler.
    #[test]
    fn the_registry_answers_a_file_surface_and_keeps_choices_for_it_and_the_handler() {
        let files = AttestedApp::new(
            "os.tairix.files",
            tairix_abi::PublisherId::from_raw([7; 32]),
        )
        .expect("an identity");
        let mut bench = riscos_bench("/Users/ada/Home/Apps/!Edit");
        let mut found = [tairix_abi::window_ipc::RegisteredApplication::BLANK;
            tairix_abi::window_ipc::RISCOS_APPLICATIONS_MAX];
        let mut host = bench.host();
        assert_eq!(
            host.riscos_application_seen(caller(), Some(&files), 5),
            Err(Errno::PermissionDenied),
            "not a file surface"
        );
        assert_eq!(
            host.riscos_applications(
                Some(&files),
                tairix_abi::fs::Filetype::from_low_bits(0xFFF),
                &mut found,
            ),
            Err(Errno::PermissionDenied)
        );
        assert_eq!(
            bench.relay.located,
            [(5, caller())],
            "the location is consumed"
        );

        bench.riscos.file_surface = true;
        let mut host = bench.host();
        let (key, choices) = host
            .riscos_application_seen(caller(), Some(&files), 6)
            .expect("registered");
        assert_eq!(choices, tairix_abi::window_ipc::RiscOsChoices::default());
        assert_eq!(
            host.riscos_applications(
                Some(&files),
                tairix_abi::fs::Filetype::from_low_bits(0xFFF),
                &mut found,
            ),
            Ok(0)
        );
        let bits26 = tairix_abi::window_ipc::RiscOsChoicesChange {
            profile: Some(tairix_abi::window_ipc::RiscOsProfile::Bits26),
            machine_mode: None,
            colours: None,
        };
        let chosen = tairix_abi::window_ipc::RiscOsChoices {
            profile: tairix_abi::window_ipc::RiscOsProfile::Bits26,
            machine_mode: tairix_abi::window_ipc::RiscOsMachineMode::Automatic(None),
            colours: tairix_abi::window_ipc::RiscOsColours::Automatic,
        };
        assert_eq!(
            host.remember_riscos_choices(Some(&files), key, bits26),
            Ok(chosen)
        );
        assert_eq!(
            bench
                .riscos
                .registry
                .choices_of("/Users/ada/Home/Apps/!Edit"),
            chosen
        );

        let machine = tairix_abi::window_ipc::RiscOsChoicesChange {
            profile: None,
            machine_mode: Some(tairix_abi::window_ipc::RiscOsMachineMode::On(
                tairix_abi::window_ipc::RiscOsMachine::Archimedes,
            )),
            colours: None,
        };
        bench.riscos.file_surface = false;
        assert_eq!(
            bench
                .host()
                .remember_riscos_choices(Some(&files), key, machine),
            Err(Errno::PermissionDenied)
        );
        bench.riscos.handler_app = true;
        assert_eq!(
            bench
                .host()
                .remember_riscos_choices(Some(&files), key, machine),
            Ok(tairix_abi::window_ipc::RiscOsChoices {
                machine_mode: tairix_abi::window_ipc::RiscOsMachineMode::On(
                    tairix_abi::window_ipc::RiscOsMachine::Archimedes
                ),
                ..chosen
            }),
            "the handler keeps what the user chose in it, and the profile chosen before"
        );
    }

    /// A sighting registers only an application on the user's own storage,
    /// and only a folder named as one.
    #[test]
    fn a_sighting_registers_only_an_application_folder_on_the_user_s_own_storage() {
        let files = AttestedApp::new(
            "os.tairix.files",
            tairix_abi::PublisherId::from_raw([7; 32]),
        )
        .expect("an identity");
        let mut elsewhere = riscos_bench("/Storage/Pen/!Zarch");
        elsewhere.riscos.file_surface = true;
        assert_eq!(
            elsewhere
                .host()
                .riscos_application_seen(caller(), Some(&files), 7),
            Err(Errno::NotFound),
            "one elsewhere is registered only once launched"
        );
        let mut file = riscos_bench("/Users/ada/Home/notes");
        file.riscos.file_surface = true;
        assert_eq!(
            file.host()
                .riscos_application_seen(caller(), Some(&files), 8),
            Err(Errno::OutOfRange),
            "a folder not named as an application is not one"
        );
    }

    /// A bare hand-over asks the instance for its icon-bar default and relays
    /// nothing at all; with the default refused and no window to raise, the
    /// caller launches.
    #[test]
    fn a_bare_hand_over_asks_for_the_default_and_relays_nothing() {
        let mut bench = HandOverBench::with_resident();
        assert_eq!(
            bench.ask(&HandOverTarget::Bare),
            Ok(HandOverOutcome::NotRunning)
        );
        assert_eq!(bench.desk.defaults, [resident()]);
        assert!(
            bench.relay.relayed.is_empty(),
            "a bare launch names no document"
        );
    }

    /// A pane reaches the live instance as a place to show and confers
    /// nothing; with no instance the caller starts one with the pane as its
    /// operand, and nothing was relayed or consumed for it.
    #[test]
    fn a_pane_hand_over_reaches_the_instance_and_delegates_nothing() {
        let pane =
            HandOverTarget::Pane(tairix_abi::window_ipc::PaneName::new("files").expect("a pane"));
        let mut bench = HandOverBench::with_resident();
        assert_eq!(bench.ask(&pane), Ok(HandOverOutcome::Reached));
        assert_eq!(
            bench.desk.handed,
            [(resident(), OpenEntry::Pane(String::from("files")))]
        );
        assert!(bench.relay.relayed.is_empty() && bench.relay.declined.is_empty());

        let mut idle = HandOverBench::new();
        assert_eq!(idle.ask(&pane), Ok(HandOverOutcome::NotRunning));
        assert!(idle.desk.handed.is_empty());
        assert!(idle.relay.relayed.is_empty() && idle.relay.declined.is_empty());
    }

    /// The one seat rule every chain resolves through, whichever direction it
    /// arrives from — an application's `OpenMenu` or the desktop's own
    /// backdrop press. A chain that took the grab from a password field or a
    /// trusted file choice would be the defect this refusal exists to stop.
    #[test]
    fn no_chain_is_carried_on_a_held_seat_or_a_screen_with_no_extent() {
        let screen = Rect::new(0, 0, 640, 480);
        assert_eq!(seat_menu_refusal(screen, false), None);
        assert_eq!(
            seat_menu_refusal(screen, true),
            Some(MenuRefusal::SeatBusy),
            "a lock screen or the trusted picker holds the seat"
        );
        assert_eq!(
            seat_menu_refusal(Rect::EMPTY, false),
            Some(MenuRefusal::NoDisplay)
        );
        assert_eq!(
            seat_menu_refusal(Rect::EMPTY, true),
            Some(MenuRefusal::NoDisplay),
            "no display is the answer before the seat is even consulted"
        );
    }

    /// An accepted open composes a focused desktop window, records both
    /// id mappings, and cascades successive origins.
    #[test]
    fn open_composes_a_window_and_maps_both_ids() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(
                window_owner(1),
                7,
                &mode(64, 48, DisplayFormat::Rgba8888),
                "files",
                WindowSizing::default(),
            )
            .expect("opens");
            host.window_opened(
                window_owner(1),
                9,
                &mode(64, 48, DisplayFormat::Rgba8888),
                "terminal",
                WindowSizing::default(),
            )
            .expect("opens");
        }
        assert_eq!(windows.len(), 2);
        let wm_of_7 = windows.records.get(&7).expect("recorded").wm;
        assert_eq!(windows.ipc_id(wm_of_7), Some(7));
        let origin_7 = compositor.window(wm_of_7).expect("live").origin();
        let wm_of_9 = windows.records.get(&9).expect("recorded").wm;
        let origin_9 = compositor.window(wm_of_9).expect("live").origin();
        assert_ne!(origin_7, origin_9, "successive opens cascade");
    }

    /// A present converts exactly the damaged pixels — in both channel
    /// orders — into the composed window's surface, leaving undamaged
    /// content intact.
    #[test]
    fn present_converts_damaged_pixels_in_both_formats() {
        for (format, bytes, want) in [
            (
                DisplayFormat::Rgba8888,
                [0x11u8, 0x22, 0x33, 0xFF],
                Color::rgba(0x11, 0x22, 0x33, 0xFF),
            ),
            (
                DisplayFormat::Bgra8888,
                [0x33u8, 0x22, 0x11, 0xFF],
                Color::rgba(0x11, 0x22, 0x33, 0xFF),
            ),
        ] {
            let (mut shell, mut compositor) = desktop();
            let mut windows = SessionWindows::new();
            let mut picker = RecordingSlot::default();
            let m = mode(4, 4, format);
            {
                let mut absent = Absent::new();
                let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
                host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
                    .expect("opens");
                // One frame with the probe pixel at (2, 1).
                let mut frame = [0u8; 4 * 4 * 4];
                let offset = (4 + 2) * 4;
                frame[offset..offset + 4].copy_from_slice(&bytes);
                host.window_presented(
                    1,
                    &m,
                    &frame,
                    &one(DamageRect {
                        x: 2,
                        y: 1,
                        width_px: 1,
                        height_px: 1,
                    }),
                )
                .expect("presents");
            }
            let wm = windows.records.get(&1).expect("live").wm;
            let window = compositor.window(wm).expect("composited");
            assert_eq!(window.content_pixel(2, 1), Some(want.premultiply()));
            // An undamaged pixel of a first frame is simply one the client has
            // yet to paint, which is why the whole client area is marked.
            assert_eq!(
                window.content_pixel(0, 0),
                Some(Color::rgba(0, 0, 0, 0).premultiply())
            );
        }
    }

    /// A served window's pixels are its application's, so the session shows
    /// the window when the application first presents into it — not when it
    /// asks for one.
    ///
    /// The reported defect: `view` launched on its own opens a window, then
    /// asks the session's trusted picker for a document. Mapped at create,
    /// it flashed an empty near-black window and left it sitting behind the
    /// chooser for as long as the user took to choose. Opened off screen it
    /// appears with the picture in it. The task is listed throughout, so the
    /// application is reachable while it gets ready.
    #[test]
    fn a_served_window_is_shown_by_its_clients_first_present() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(64, 48, DisplayFormat::Rgba8888);
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(window_owner(1), 7, &m, "view", WindowSizing::default())
                .expect("opens");
        }
        let wm = windows.wm_id(7).expect("recorded");
        let window = compositor.window(wm).expect("live");
        assert!(!window.is_visible(), "an unpresented window is off screen");
        assert!(
            !window.has_content(),
            "nothing was allocated for pixels the client has yet to send"
        );
        assert_ne!(
            shell.router().focused(),
            Some(wm),
            "a window nobody can see must not hold the keyboard"
        );
        assert!(
            shell.tasks().task_for(wm).is_some(),
            "the task is listed while its application gets ready"
        );

        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_presented(7, &m, &[0u8; 64 * 48 * 4], &whole(&m))
                .expect("presents");
        }
        let window = compositor.window(wm).expect("live");
        assert!(window.is_visible(), "the first present maps the window");
        assert!(window.has_content());
        assert_eq!(shell.router().focused(), Some(wm), "and gives it focus");
    }

    /// A frame region: what an engine under test maps, of the length asked, or
    /// the frame a test shows.
    pub(crate) struct MappedRegion(Vec<u8>);

    impl tairix_display::FrameRegion for MappedRegion {
        fn bytes(&self) -> &[u8] {
            &self.0
        }
    }

    /// A frame holding `bytes`, as the latch shares one.
    pub(super) fn shared_frame(bytes: &[u8]) -> SharedFrame {
        let region = alloc::sync::Arc::new(MappedRegion(bytes.to_vec()));
        SharedFrame::new(region, 0, bytes.len()).expect("the whole region")
    }

    /// A mapper handing an engine under test regions filled with the byte it holds.
    pub(crate) struct Mapper(u8);

    impl tairix_display::ShmMapper for Mapper {
        type Region = MappedRegion;
        fn map(&mut self, _: ProcId, _: u64, min_len: usize) -> Result<MappedRegion, Errno> {
            Ok(MappedRegion(vec![self.0; min_len]))
        }
    }

    /// Every caller of an engine under test: process 1, running the
    /// application it holds, if any.
    struct Caller(Option<AttestedApp>);

    impl tairix_window::CallerIdentity for Caller {
        fn caller(&mut self, _: u64) -> Result<ProcId, Errno> {
            Ok(window_owner(1))
        }
        fn caller_mailbox(&mut self, _: u64) -> Result<u64, Errno> {
            Ok(tairix_abi::window_ipc::event_endpoint_for(1))
        }
        fn caller_app(&mut self, _: u64) -> Result<Option<AttestedApp>, Errno> {
            Ok(self.0)
        }
    }

    /// A sink taking every event an engine under test delivers.
    struct Sink;

    impl tairix_window::EventSink for Sink {
        fn deliver(&mut self, _: u64, _: &WindowEvent) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// `request`, sent by `caller`, served by `server` over `host`: its reply,
    /// unless that is withheld.
    fn asked(
        server: &mut tairix_window::WindowServer<Mapper>,
        host: &mut ShellWindowHost<'_>,
        caller: &mut dyn tairix_window::CallerIdentity,
        request: &tairix_abi::window_ipc::WindowRequest,
    ) -> Option<Vec<u8>> {
        let mut wire = [0u8; tairix_abi::window_ipc::WindowRequest::MAX_WIRE_LEN];
        let len = request.encode(&mut wire).expect("encodes");
        let mut reply = [0u8; tairix_window::WINDOW_REPLY_MAX];
        match server.serve(host, &mut Sink, caller, 1, &wire[..len], &mut reply) {
            tairix_window::Served::Reply(n) => Some(reply[..n].to_vec()),
            tairix_window::Served::Withheld => None,
        }
    }

    /// [`asked`], answered at once.
    fn served(
        server: &mut tairix_window::WindowServer<Mapper>,
        host: &mut ShellWindowHost<'_>,
        caller: &mut dyn tairix_window::CallerIdentity,
        request: &tairix_abi::window_ipc::WindowRequest,
    ) -> Vec<u8> {
        asked(server, host, caller, request).expect("answered at once")
    }

    /// Every call of an engine under test from process `self.0`, running no
    /// attested application.
    struct Process(u8);

    impl tairix_window::CallerIdentity for Process {
        fn caller(&mut self, _: u64) -> Result<ProcId, Errno> {
            Ok(window_owner(self.0))
        }
        fn caller_mailbox(&mut self, _: u64) -> Result<u64, Errno> {
            Ok(tairix_abi::window_ipc::event_endpoint_for(u64::from(
                self.0,
            )))
        }
        fn caller_app(&mut self, _: u64) -> Result<Option<AttestedApp>, Errno> {
            Ok(None)
        }
    }

    /// A directory source finding every folder empty.
    struct EmptyFolders;

    impl DirectorySource for EmptyFolders {
        fn list(&mut self, _: &[String]) -> Result<tairix_browse::Listing, Errno> {
            Ok(tairix_browse::Listing::Ready(Vec::new()))
        }
    }

    /// An application exiting with picks up takes them down through the
    /// engine's own teardown, pickers and holds with them, and another
    /// application's pick stays up.
    #[test]
    fn an_application_exiting_mid_pick_takes_only_its_own_picks_down() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = SessionPicker::new(|| EmptyFolders);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        let mut server = tairix_window::WindowServer::new(Mapper(0), window_owner(0x5D), u64::MAX);
        let pickers: Vec<WindowId> = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let mut ranges = alloc::collections::BTreeMap::new();
            for (process, shm_handle) in [(1, 7), (1, 8), (2, 9)] {
                let mut caller = Process(process);
                let ids = ranges.entry(process).or_insert_with(|| {
                    let connected = served(
                        &mut server,
                        &mut host,
                        &mut caller,
                        &tairix_abi::window_ipc::WindowRequest::Connect,
                    );
                    tairix_abi::window_ipc::decode_connect_reply(&connected)
                        .expect("connected")
                        .ids
                });
                let window_id = ids.mint().expect("a fresh range names a window");
                let create = tairix_abi::window_ipc::WindowRequest::Create {
                    window_id,
                    shm_handle,
                    event_endpoint: tairix_abi::window_ipc::event_endpoint_for(u64::from(process)),
                    frame_count: 2,
                    width_px: m.width_px,
                    height_px: m.height_px,
                    stride_bytes: m.stride_bytes,
                    format: m.format,
                    title: tairix_abi::window_ipc::WindowTitle::new("w").expect("a title"),
                    sizing: WindowSizing::default(),
                };
                let opened = served(&mut server, &mut host, &mut caller, &create);
                assert_eq!(tairix_abi::reply::decode_status_reply(&opened), Ok(()));
                let pick = tairix_abi::window_ipc::WindowRequest::PickFile {
                    window_id,
                    purpose: PickPurpose::Open,
                };
                let asked = served(&mut server, &mut host, &mut caller, &pick);
                assert_eq!(tairix_abi::reply::decode_status_reply(&asked), Ok(()));
            }
            let pickers = host
                .windows
                .pick_holds
                .values()
                .map(|hold| hold.by)
                .collect();
            server.client_exited(&mut host, window_owner(1));
            pickers
        };
        assert_eq!(pickers.len(), 3, "each window's pick holds it");
        assert!(
            pickers[..2]
                .iter()
                .all(|wm| compositor.window(*wm).is_none()),
            "the exited application's pickers are gone"
        );
        assert!(compositor.window(pickers[2]).is_some(), "the other's stays");
        assert_eq!(windows.pick_holds.len(), 1, "with its hold alone");
        assert!(picker.numbered(1).is_none() && picker.numbered(2).is_none());
        assert!(picker.numbered(3).is_some());
    }

    /// A served window is mapped by the latch that shows its first frame, not
    /// by the request that presented it: the engine records a present, and the
    /// desktop's next frame shows it.
    #[test]
    fn a_window_is_mapped_when_the_latch_shows_its_first_frame() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let mut server = tairix_window::WindowServer::new(Mapper(0), window_owner(0x5D), u64::MAX);
        let id = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let connected = served(
                &mut server,
                &mut host,
                &mut Caller(None),
                &tairix_abi::window_ipc::WindowRequest::Connect,
            );
            let id = tairix_abi::window_ipc::decode_connect_reply(&connected)
                .expect("connected")
                .ids
                .mint()
                .expect("a fresh range names a window");
            let create = tairix_abi::window_ipc::WindowRequest::Create {
                window_id: id,
                shm_handle: 7,
                event_endpoint: tairix_abi::window_ipc::event_endpoint_for(1),
                frame_count: 2,
                width_px: m.width_px,
                height_px: m.height_px,
                stride_bytes: m.stride_bytes,
                format: m.format,
                title: tairix_abi::window_ipc::WindowTitle::new("w").expect("a title"),
                sizing: WindowSizing::default(),
            };
            let opened = served(&mut server, &mut host, &mut Caller(None), &create);
            assert_eq!(tairix_abi::reply::decode_status_reply(&opened), Ok(()));
            let present = tairix_abi::window_ipc::WindowRequest::Present {
                window_id: id,
                frame_index: 1,
                serial: 1,
                damage: whole(&m),
            };
            let recorded = served(&mut server, &mut host, &mut Caller(None), &present);
            tairix_abi::reply::decode_status_reply(&recorded).expect("recorded");
            id
        };
        let wm = windows.wm_id(id).expect("recorded");
        assert!(
            !compositor.window(wm).expect("live").is_visible(),
            "a recorded frame is not yet shown"
        );
        server.latch(&mut FrameShow {
            shell: &mut shell,
            compositor: &mut compositor,
            windows: &mut windows,
            seat_held: false,
        });
        assert!(
            compositor.window(wm).expect("live").is_visible(),
            "the latch that shows it maps the window"
        );
    }

    /// A session serving two windows, for tests of what becomes of their frames:
    /// what one serve pass borrows, the engine, and the windows' frame shape.
    pub(crate) struct FateRig {
        shell: DesktopShell,
        pub(crate) compositor: Compositor,
        pub(crate) windows: SessionWindows,
        picker: RecordingSlot,
        pub(crate) server: tairix_window::WindowServer<Mapper>,
        mode: DisplayMode,
        /// The frame each window presents next.
        next: BTreeMap<u64, u32>,
    }

    impl FateRig {
        /// The rig, connected, with windows `a` and `b` open.
        fn opened() -> (Self, u64, u64) {
            Self::shaped(mode(4, 4, DisplayFormat::Rgba8888), 0)
        }

        /// The rig, its windows' frames shaped as `mode` and every byte of them
        /// `fill`.
        pub(crate) fn shaped(mode: DisplayMode, fill: u8) -> (Self, u64, u64) {
            let (shell, compositor) = desktop();
            let mut rig = Self {
                shell,
                compositor,
                windows: SessionWindows::new(),
                picker: RecordingSlot::default(),
                server: tairix_window::WindowServer::new(
                    Mapper(fill),
                    window_owner(0x5D),
                    u64::MAX,
                ),
                mode,
                next: BTreeMap::new(),
            };
            let connected = rig.serve(&tairix_abi::window_ipc::WindowRequest::Connect);
            let mut ids = tairix_abi::window_ipc::decode_connect_reply(&connected)
                .expect("connected")
                .ids;
            let (a, b) = (ids.mint().expect("a"), ids.mint().expect("b"));
            for window_id in [a, b] {
                let create = tairix_abi::window_ipc::WindowRequest::Create {
                    window_id,
                    shm_handle: 7,
                    event_endpoint: tairix_abi::window_ipc::event_endpoint_for(1),
                    frame_count: tairix_window::frames::FRAME_COUNT,
                    width_px: rig.mode.width_px,
                    height_px: rig.mode.height_px,
                    stride_bytes: rig.mode.stride_bytes,
                    format: rig.mode.format,
                    title: tairix_abi::window_ipc::WindowTitle::new("w").expect("a title"),
                    sizing: RESIZABLE,
                };
                let opened = rig.serve(&create);
                assert_eq!(tairix_abi::reply::decode_status_reply(&opened), Ok(()));
            }
            (rig, a, b)
        }

        /// `request`'s reply, served over a bridge of the rig's parts.
        pub(crate) fn serve(&mut self, request: &tairix_abi::window_ipc::WindowRequest) -> Vec<u8> {
            self.ask(request).expect("answered at once")
        }

        /// [`Self::serve`], unless the reply is withheld.
        pub(crate) fn ask(
            &mut self,
            request: &tairix_abi::window_ipc::WindowRequest,
        ) -> Option<Vec<u8>> {
            let mut absent = Absent::new();
            let mut host = absent.host(
                &mut self.shell,
                &mut self.compositor,
                &mut self.windows,
                &mut self.picker,
            );
            asked(&mut self.server, &mut host, &mut Caller(None), request)
        }

        /// Window `window_id` presents `serial`, and the desktop's next frame
        /// latches it.
        pub(crate) fn present(&mut self, window_id: u64, serial: u64) {
            let next = self.next.entry(window_id).or_default();
            let frame_index = *next;
            *next = (*next + 1) % tairix_window::frames::FRAME_COUNT;
            let request = tairix_abi::window_ipc::WindowRequest::Present {
                window_id,
                frame_index,
                serial,
                damage: whole(&self.mode),
            };
            tairix_abi::reply::decode_status_reply(&self.serve(&request)).expect("recorded");
            self.latch();
        }

        /// Show every window's newest present.
        pub(crate) fn latch(&mut self) {
            self.server.latch(&mut FrameShow {
                shell: &mut self.shell,
                compositor: &mut self.compositor,
                windows: &mut self.windows,
                seat_held: false,
            });
        }

        /// Whether window `a`'s pixels are what is on screen.
        fn shows(&self, a: u64) -> impl Fn(WindowId) -> bool {
            let wm = self.windows.wm_id(a).expect("open");
            move |shown| shown == wm
        }
    }

    /// Window `window_id`'s fate: `serial` finished at `at_ns`, shown or not.
    fn fate(window_id: u64, serial: u64, at_ns: u64, shown: bool) -> WindowEvent {
        WindowEvent::FramePresented {
            window_id,
            serial,
            at_ns,
            shown,
        }
    }

    /// A present a queued desktop frame carried is finished at the latch of
    /// the display configuration that queued it, once, and not by another
    /// configuration's latch or an earlier present's.
    #[test]
    fn a_queued_frames_presents_are_finished_at_its_latch() {
        let (mut rig, a, b) = FateRig::opened();
        let shows_a = rig.shows(a);
        rig.present(a, 3);
        rig.present(b, 5);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 2 }, 100, &shows_a);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "waiting on the latch"
        );
        let latch = |seq, at_ns| OnScreen { seq, at_ns };
        rig.windows.frame_on_screen(8, latch(2, 150));
        rig.windows.frame_on_screen(9, latch(1, 150));
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "another configuration's latch, and an earlier present's, finish nothing"
        );
        rig.windows.frame_on_screen(9, latch(2, 160));
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 3, 160, true), fate(b, 5, 160, false)],
            "finished at the latch's moment, shown where the window is on screen"
        );
        rig.windows.frame_on_screen(9, latch(3, 170));
        assert!(rig.windows.take_owed_events().is_empty(), "and only once");
    }

    /// A display ring on event port 9 whose every present queues, latching
    /// at `latch_at_ns` when the ring is next drained.
    struct LatchingRing {
        mode: DisplayMode,
        queued: Option<u64>,
        on_screen: Option<OnScreen>,
        next_seq: u64,
        latch_at_ns: u64,
    }

    impl LatchingRing {
        /// A ring for `screen` with present `queued` in flight and nothing
        /// yet on screen.
        fn queuing(screen: tairix_wm::Rect, queued: u64, latch_at_ns: u64) -> Self {
            Self {
                mode: mode(screen.width, screen.height, DisplayFormat::Rgba8888),
                queued: Some(queued),
                on_screen: None,
                next_seq: queued,
                latch_at_ns,
            }
        }
    }

    impl FrameRing for LatchingRing {
        fn events_port(&self) -> u64 {
            9
        }

        fn on_screen(&self) -> Option<OnScreen> {
            self.on_screen
        }

        fn queued(&self) -> Option<u64> {
            self.queued
        }

        fn take_events(&mut self) -> bool {
            let Some(seq) = self.queued.take() else {
                return false;
            };
            self.on_screen = Some(OnScreen {
                seq,
                at_ns: self.latch_at_ns,
            });
            true
        }
    }

    impl tairix_display::Presenter for LatchingRing {
        fn mode(&self) -> DisplayMode {
            self.mode
        }

        fn ready(&self) -> bool {
            self.queued.is_none()
        }

        fn present(&mut self, _: &[u8], _: &[DamageRect]) -> Result<(), DriverError> {
            self.next_seq += 1;
            self.queued = Some(self.next_seq);
            Ok(())
        }

        fn set_power(&mut self, _: DisplayPower) -> Result<(), DriverError> {
            Ok(())
        }
    }

    /// How a ring took a frame is read from what changed on it: a newer
    /// present on screen is shown, a newer one queued awaits its latch, and
    /// with neither the frame was put off while damage is owed, or changed
    /// nothing; with no ring it went nowhere.
    #[test]
    fn a_frames_outcome_is_what_changed_on_the_ring_it_went_to() {
        let screen = tairix_wm::Rect::new(0, 0, 4, 4);
        let mut ring = LatchingRing::queuing(screen, 2, 150);
        let latched = Some(OnScreen { seq: 1, at_ns: 90 });
        ring.on_screen = latched;
        let none: Option<&LatchingRing> = None;
        assert_eq!(FrameOutcome::of(none, None, true), FrameOutcome::Unsent);
        assert_eq!(
            FrameOutcome::of(Some(&ring), Some((latched, None)), false),
            FrameOutcome::Queued { port: 9, seq: 2 }
        );
        assert_eq!(
            FrameOutcome::of(Some(&ring), Some((None, Some(2))), false),
            FrameOutcome::Shown { at_ns: 90 }
        );
        assert_eq!(
            FrameOutcome::of(Some(&ring), Some((latched, Some(2))), true),
            FrameOutcome::Deferred
        );
        assert_eq!(
            FrameOutcome::of(Some(&ring), Some((latched, Some(2))), false),
            FrameOutcome::Unchanged { port: 9 }
        );
    }

    /// Draining a ring reports the latch it takes, finishing the presents
    /// its queued frame carried once, and a drain that takes nothing
    /// releases nothing.
    #[test]
    fn a_latch_taken_from_the_ring_finishes_the_presents_it_showed() {
        let (mut rig, a, _) = FateRig::opened();
        let shows_a = rig.shows(a);
        rig.present(a, 3);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 1 }, 100, &shows_a);
        let mut display = LatchingRing::queuing(rig.compositor.screen_rect(), 1, 150);
        assert!(
            rig.windows.take_latches(&mut display),
            "the latch frees a frame"
        );
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 3, 150, true)]);
        assert!(
            !rig.windows.take_latches(&mut display),
            "nothing more posted"
        );
        assert!(rig.windows.take_owed_events().is_empty(), "and told once");
    }

    /// A latch the screen's fade to black takes still finishes the presents
    /// its frame showed, as shown, so the dark that follows finds nothing
    /// left awaiting it to finish unseen.
    #[test]
    fn a_latch_taken_while_the_screen_fades_to_black_finishes_the_presents_it_showed() {
        let (mut rig, a, _) = FateRig::opened();
        let shows_a = rig.shows(a);
        rig.present(a, 3);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 1 }, 100, &shows_a);
        let mut display = LatchingRing::queuing(rig.compositor.screen_rect(), 1, 150);
        let clock = core::cell::Cell::new(200);
        let mut fade = crate::fade::ScreenFade::dark(clock.get(), &mut rig.compositor);
        fade.arrive(clock.get(), &mut rig.compositor);
        crate::fade::fade_to_black(
            &mut fade,
            &mut rig.compositor,
            &mut display,
            &mut rig.windows,
            || clock.get(),
            |ns| clock.set(clock.get().saturating_add(ns)),
        );
        assert!(fade.settled(), "the fade ran to black");
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 3, 150, true)]);
        rig.windows
            .frame_handed(FrameOutcome::Unsent, 900, |_| false);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "the dark finds nothing awaiting"
        );
    }

    /// A present the display showed, one whose frame changed nothing on
    /// screen and one whose frame can reach no display are finished at once;
    /// one a frame handed over still waits on is finished unseen; a dropped
    /// present is finished unseen once timed; an unknown window is told
    /// nothing.
    #[test]
    fn a_shown_unsent_superseded_or_dropped_present_is_finished_at_once() {
        let (mut rig, a, b) = FateRig::opened();
        let shows_a = rig.shows(a);
        rig.present(a, 7);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 4 }, 200, &shows_a);
        rig.present(b, 8);
        rig.windows
            .frame_handed(FrameOutcome::Shown { at_ns: 300 }, 310, |_| true);
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 7, 310, false), fate(b, 8, 300, true)],
            "a frame handed while a latch is awaited finishes what waited, unseen"
        );
        rig.present(a, 9);
        rig.windows
            .frame_handed(FrameOutcome::Unsent, 400, |_| true);
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 9, 400, false)]);
        rig.windows
            .frame_handed(FrameOutcome::Unsent, 410, |_| true);
        assert!(rig.windows.take_owed_events().is_empty(), "nothing latched");
        rig.present(a, 10);
        rig.present(b, 11);
        rig.windows
            .frame_handed(FrameOutcome::Unchanged { port: 9 }, 420, &shows_a);
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 10, 420, true), fate(b, 11, 420, false)],
            "a frame that changed nothing leaves each window shown as it stands"
        );

        rig.windows.frames_unseen(b, 12);
        rig.windows.frames_unseen(0xDEAD, 1);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "untimed until taken"
        );
        rig.windows.time_unseen(500);
        assert_eq!(rig.windows.take_owed_events(), [fate(b, 12, 500, false)]);
        rig.windows.time_unseen(510);
        assert!(rig.windows.take_owed_events().is_empty(), "each told once");
    }

    /// A frame the display could not take yet, and one that changed nothing on
    /// the configuration a queued present waits on, finish nothing: the
    /// queued present is still the display's to report, and what was latched
    /// goes with a later frame or with the queued one. An undamaged wake
    /// finished both unseen.
    #[test]
    fn a_frame_put_off_or_unchanged_leaves_a_queued_present_to_its_latch() {
        let (mut rig, a, b) = FateRig::opened();
        let shows_a = rig.shows(a);
        let latch = |seq, at_ns| OnScreen { seq, at_ns };
        rig.present(a, 3);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 2 }, 100, &shows_a);
        rig.windows
            .frame_handed(FrameOutcome::Unchanged { port: 9 }, 110, &shows_a);
        rig.windows
            .frame_handed(FrameOutcome::Deferred, 120, &shows_a);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "the queued present still waits on its latch"
        );
        rig.present(b, 5);
        rig.windows
            .frame_handed(FrameOutcome::Unchanged { port: 9 }, 130, &shows_a);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "what changed nothing joins the present queued before it"
        );
        rig.windows.frame_on_screen(9, latch(2, 150));
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 3, 150, true), fate(b, 5, 150, false)]
        );

        rig.present(a, 7);
        rig.windows
            .frame_handed(FrameOutcome::Deferred, 200, &shows_a);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "put off, the latched present goes with a later frame"
        );
        rig.windows
            .frame_handed(FrameOutcome::Shown { at_ns: 300 }, 310, &shows_a);
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 7, 300, true)]);

        rig.present(a, 9);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 4 }, 400, &shows_a);
        rig.present(b, 11);
        rig.windows
            .frame_handed(FrameOutcome::Unchanged { port: 10 }, 410, &shows_a);
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 9, 410, false), fate(b, 11, 410, false)],
            "another configuration answered, so the one waited on never will"
        );
    }

    /// A window is told its presents' fates in serial order: a present dropped
    /// unshown after an earlier one was queued is told first, and the queued
    /// one's latch then tells nothing, the later fate having finished it.
    #[test]
    fn fates_are_told_in_serial_order() {
        let (mut rig, a, _) = FateRig::opened();
        let shows_a = rig.shows(a);
        rig.present(a, 3);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 2 }, 100, &shows_a);
        rig.windows.frames_unseen(a, 4);
        rig.windows.time_unseen(120);
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 4, 120, false)]);
        rig.windows
            .frame_on_screen(9, OnScreen { seq: 2, at_ns: 150 });
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "present 3 was finished with present 4"
        );
    }

    /// A present the latch cannot show is finished unseen, once, though its
    /// frame is tried again: a client paced by its fates is never left waiting
    /// on a refusal that lasts, and the frame shown later tells nothing more.
    #[test]
    fn a_refused_present_is_finished_unseen_once() {
        let (mut rig, a, _) = FateRig::opened();
        let refuse = |rig: &mut FateRig, serial, first| {
            tairix_window::FrameHost::frame_refused(
                &mut FrameShow {
                    shell: &mut rig.shell,
                    compositor: &mut rig.compositor,
                    windows: &mut rig.windows,
                    seat_held: false,
                },
                a,
                serial,
                Errno::OutOfMemory,
                first,
            );
        };
        refuse(&mut rig, 3, true);
        rig.windows.time_unseen(200);
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 3, 200, false)]);
        refuse(&mut rig, 4, false);
        rig.windows.time_unseen(210);
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 4, 210, false)]);
        rig.windows.frame_latched(a, 4);
        rig.windows
            .frame_handed(FrameOutcome::Shown { at_ns: 220 }, 230, |_| true);
        assert!(
            rig.windows.take_owed_events().is_empty(),
            "shown at last, it was already told"
        );
    }

    /// Whether a queued present is shown is what the frame queued showed of
    /// its window, not what the screen shows by the time that frame latches.
    #[test]
    fn a_queued_present_is_shown_as_the_frame_queued_showed_it() {
        let (mut rig, a, b) = FateRig::opened();
        rig.present(a, 3);
        rig.present(b, 5);
        rig.windows
            .frame_handed(FrameOutcome::Queued { port: 9, seq: 2 }, 100, |_| true);
        rig.windows
            .frame_on_screen(9, OnScreen { seq: 2, at_ns: 150 });
        assert_eq!(
            rig.windows.take_owed_events(),
            [fate(a, 3, 150, true), fate(b, 5, 150, true)]
        );
    }

    /// Each owed event is delivered once, oldest first, and what delivering
    /// one owes waits for the next pass rather than running on in this one.
    #[test]
    fn owed_events_are_delivered_once_and_what_delivery_owes_waits() {
        let (mut rig, a, _) = FateRig::opened();
        let _ = rig.windows.take_owed_events();
        rig.windows.frames_unseen(a, 1);
        rig.windows.frames_unseen(a, 2);
        rig.windows.time_unseen(10);
        let mut delivered = Vec::new();
        rig.windows.deliver_owed(|windows, event| {
            delivered.push(event);
            windows.frames_unseen(a, 3);
            windows.time_unseen(20);
        });
        assert_eq!(
            delivered,
            [fate(a, 1, 10, false), fate(a, 2, 10, false)],
            "what was owed when the pass began"
        );
        assert_eq!(rig.windows.take_owed_events(), [fate(a, 3, 20, false)]);
    }

    /// A present maps a window that has never been on screen, and only that
    /// one: a window the *user* minimised stays minimised however often its
    /// application keeps painting.
    #[test]
    fn a_present_never_un_minimises_a_window_the_user_minimised() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(64, 48, DisplayFormat::Rgba8888);
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_full(&mut host, 7, 64, 48, WindowSizing::default())
        };
        assert!(compositor.window(wm).expect("live").is_visible());
        assert!(shell.minimize_window(&mut compositor, wm));

        // A clock, a progress bar, a blinking cursor: an application carries
        // on presenting into a minimised window.
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_presented(7, &m, &[0x40u8; 64 * 48 * 4], &whole(&m))
                .expect("presents");
        }
        assert!(
            !compositor.window(wm).expect("live").is_visible(),
            "a present un-minimised a window the user put away"
        );
    }

    /// A served window is announced on screen once its first present has
    /// landed and a frame has been taken — once, and never before.
    #[test]
    fn a_window_is_reported_shown_once_its_first_frame_has_been_taken() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let present = |shell: &mut _, compositor: &mut _, windows: &mut _, why: &str| {
            hosted(shell, compositor, windows, |host| {
                host.window_presented(1, &m, &[0u8; 4 * 4 * 4], &whole(&m))
                    .expect(why);
            });
        };
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
                .expect("opens");
        });
        // Opened but never presented: the window is off screen, so there is
        // nothing of the application's to announce, and the settle check that
        // takes locks and walks the compositor is not asked.
        assert_eq!(shown(&mut windows), Vec::<u64>::new());
        assert!(!settle_asked(&mut windows));
        present(&mut shell, &mut compositor, &mut windows, "presents");
        // A frame the desktop drew provisionally holds the announcement for
        // the first one it drew settled.
        assert!(settle_asked(&mut windows), "an announcement is pending");
        assert_eq!(shown_unsettled(&mut windows), Vec::<u64>::new());
        assert_eq!(shown_unsettled(&mut windows), Vec::<u64>::new());
        assert_eq!(shown(&mut windows), alloc::vec![1]);
        // The announcement is one-shot: a later frame, and a later present,
        // say nothing more about a window already seen.
        assert_eq!(shown(&mut windows), Vec::<u64>::new());
        assert!(!settle_asked(&mut windows), "nothing is pending");
        present(&mut shell, &mut compositor, &mut windows, "presents again");
        assert_eq!(shown(&mut windows), Vec::<u64>::new());

        // A release is the one thing that makes it news again: the window
        // composites transparent until its app answers the redraw, so the
        // record must stop claiming its pixels are on screen and start again
        // from the frame that brings them back.
        windows.content_released(1);
        assert_eq!(shown(&mut windows), Vec::<u64>::new(), "not yet re-painted");
        present(
            &mut shell,
            &mut compositor,
            &mut windows,
            "re-attached and presents",
        );
        assert_eq!(shown(&mut windows), alloc::vec![1]);
        assert_eq!(shown(&mut windows), Vec::<u64>::new(), "one-shot again");
        // A window the session never knew is not invented by a release.
        windows.content_released(9999);
        assert_eq!(shown(&mut windows), Vec::<u64>::new());
    }

    /// Each window is announced on its own first frame, so one application
    /// opening a second window announces exactly that window — which is what
    /// makes the announcement a per-window fact rather than a per-app one.
    #[test]
    fn each_window_is_reported_on_its_own_first_frame() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let owner = window_owner(1);
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(owner, 1, &m, "one", WindowSizing::default())
                .expect("opens");
            host.window_opened(owner, 2, &m, "two", WindowSizing::default())
                .expect("opens");
            host.window_presented(1, &m, &[0u8; 4 * 4 * 4], &whole(&m))
                .expect("presents");
        }
        // Only the window that painted; its sibling is still awaited.
        assert_eq!(shown(&mut windows), alloc::vec![1]);
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_presented(2, &m, &[0u8; 4 * 4 * 4], &whole(&m))
                .expect("presents");
        }
        assert_eq!(shown(&mut windows), alloc::vec![2]);
    }

    /// A window the engine authorised is raised and takes the keyboard; a raise
    /// asked while the seat is held, or for a window the session never served,
    /// is refused and changes nothing.
    #[test]
    fn an_authorised_raise_brings_a_window_forward_with_the_keyboard() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let owner = window_owner(1);
        let mut with_host = |held: bool, act: &mut dyn FnMut(&mut ShellWindowHost<'_>)| {
            let mut absent = Absent::new();
            let mut host = ShellWindowHost {
                seat_held: held,
                ..absent.host(&mut shell, &mut compositor, &mut windows, &mut picker)
            };
            act(&mut host);
        };
        with_host(false, &mut |host| {
            for (id, title) in [(1, "one"), (2, "two")] {
                host.window_opened(owner, id, &m, title, WindowSizing::default())
                    .expect("opens");
                host.window_presented(id, &m, &[0u8; 4 * 4 * 4], &whole(&m))
                    .expect("presents");
            }
            assert_eq!(
                host.focused_window(),
                Some(2),
                "the newest took the keyboard"
            );
            assert_eq!(host.raise_requested(1), Ok(()));
            assert_eq!(host.focused_window(), Some(1));
            assert_eq!(host.raise_requested(99), Err(Errno::NotFound));
        });
        with_host(true, &mut |host| {
            assert_eq!(host.raise_requested(2), Err(Errno::SeatBusy));
            assert_eq!(host.focused_window(), Some(1), "nothing moved");
        });
    }

    /// The bench with [`resident`] running the desktop's file manager, whose
    /// documents tell the path `location`.
    fn reveal_bench(location: Option<&'static str>) -> HandOverBench {
        let mut bench = HandOverBench::new();
        let files = tairix_appstore::bundle_of_entry(tairix_abi::FILES_RUN_PATH)
            .expect("the file manager's entry names its bundle");
        bench.bar.residents.push((String::from(files), resident()));
        bench.relay.location = location;
        bench
    }

    impl HandOverBench {
        /// Ask the session to reveal the document behind `window` for
        /// [`caller`], telling where it is through location 41.
        fn reveal(&mut self, window: u64) -> Result<(), Errno> {
            let mut absent = Absent::new();
            let mut host = ShellWindowHost {
                apps: &mut self.bar,
                menu: &mut self.menu,
                seat_held: self.seat_held,
                relay: &mut self.relay,
                wallpapers: &mut self.gallery,
                clipboard: &mut self.clipboard,
                ..absent.host(
                    &mut self.shell,
                    &mut self.compositor,
                    &mut self.windows,
                    &mut self.picker,
                )
            };
            host.reveal_requested(&mut self.desk, caller(), window, 41)
        }
    }

    /// The file manager is handed the document's path, and lent the raise
    /// that brings its folder forward, only from the window the user is
    /// working in; the location is read, and so consumed, whatever the
    /// answer.
    #[test]
    fn a_reveal_hands_the_file_manager_the_path_only_from_the_window_the_user_works_in() {
        let mut bench = reveal_bench(Some("/Users/ada/Home/notes.txt"));
        bench.open(caller(), 9);
        assert_eq!(bench.reveal(9), Err(Errno::PermissionDenied));
        assert!(bench.desk.handed.is_empty());
        bench.work_in(9);
        assert_eq!(bench.reveal(9), Ok(()));
        assert_eq!(
            bench.desk.handed,
            [(
                resident(),
                OpenEntry::Path(String::from("/Users/ada/Home/notes.txt"))
            )]
        );
        assert_eq!(
            bench.desk.activations,
            [Activation::Granted { focus: Some(9) }]
        );
        assert_eq!(bench.relay.located, [(41, caller()), (41, caller())]);
    }

    /// A reveal of another application's window, of a document that cannot
    /// be located, or with no file manager to show it, hands nothing over
    /// and is on the audit trail.
    #[test]
    fn a_reveal_that_cannot_be_carried_out_hands_nothing_over_and_is_recorded() {
        static AUDIT: RevealAudit = RevealAudit(core::sync::atomic::AtomicUsize::new(0));
        let refused = || AUDIT.0.load(core::sync::atomic::Ordering::Relaxed);
        let mut bench = reveal_bench(Some("/Users/ada/Home/notes.txt"));
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        bench.open(resident(), 5);
        bench.open(caller(), 9);
        bench.work_in(9);
        assert_eq!(bench.reveal(5), Err(Errno::NotFound), "not the caller's");
        assert_eq!(refused(), 1);
        bench.relay.location = None;
        assert_eq!(bench.reveal(9), Err(Errno::PermissionDenied));
        assert_eq!(refused(), 2);
        bench.bar.residents.clear();
        bench.relay.location = Some("/Users/ada/Home/notes.txt");
        assert_eq!(
            bench.reveal(9),
            Err(Errno::NotFound),
            "the desktop launches nothing on an application's behalf"
        );
        assert_eq!(refused(), 3);
        assert!(bench.desk.handed.is_empty());
        assert_eq!(bench.relay.located.len(), 3, "every location was consumed");
    }

    impl HandOverBench {
        /// Answer, as [`caller`], the save dropped on `window` and numbered 3
        /// with `location`.
        fn save_into(&mut self, window: u64, location: u64) -> Result<(), Errno> {
            self.host().save_into(caller(), window, 3, location)
        }
    }

    /// A dropped save's folder reaches the picker only from the owner of the
    /// window it was dropped on, and only for the drop it awaits; the
    /// location is read, and so consumed, whatever the answer.
    #[test]
    fn a_dropped_saves_folder_reaches_the_picker_only_from_the_windows_owner() {
        let mut bench = HandOverBench::new();
        bench.open(resident(), 5);
        bench.open(caller(), 9);
        bench.picker.awaits = Some((9, 3));
        bench.relay.location = Some("/Users/ada/Home/Documents");
        assert_eq!(
            bench.save_into(5, 41),
            Err(Errno::NotFound),
            "not the caller's"
        );
        assert!(bench.picker.folders.is_empty());
        assert_eq!(bench.save_into(9, 42), Ok(()));
        assert_eq!(bench.save_into(9, 0), Ok(()), "a zero location declines");
        bench.relay.location = None;
        assert_eq!(bench.save_into(9, 43), Err(Errno::PermissionDenied));
        assert_eq!(
            bench.picker.folders,
            [
                ((9, 3), Some(String::from("/Users/ada/Home/Documents"))),
                ((9, 3), None),
                ((9, 3), None),
            ],
            "a folder that cannot be located declines"
        );
        bench.picker.awaits = None;
        bench.relay.location = Some("/Users/ada/Home/Documents");
        assert_eq!(
            bench.save_into(9, 44),
            Err(Errno::NotFound),
            "no drop awaits it"
        );
        assert_eq!(
            bench.relay.located,
            [41, 42, 43, 44].map(|location| (location, caller())),
            "every location was consumed"
        );
    }

    /// A window's first screensaver picture after the list was read to its
    /// end says the catalogue reached a chooser, once per listing: a
    /// wallpaper's picture and a second screensaver's say nothing.
    #[test]
    fn a_listed_catalogue_is_recorded_once_when_a_chooser_first_asks_for_a_picture() {
        static AUDIT: CatalogueAudit = CatalogueAudit(core::sync::atomic::AtomicUsize::new(0));
        let shown = || AUDIT.0.load(core::sync::atomic::Ordering::Relaxed);
        let mut bench = HandOverBench::new();
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
        let own = AttestedApp::new("os.tairix.desktop", publisher).expect("identity");
        bench.shell.set_own_app(Some(own));
        let settings =
            AttestedApp::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher).expect("identity");
        let savers = SaverCatalog::default();
        let desktop = DesktopSettings::default();
        let mut host = ShellWindowHost {
            seat_held: false,
            screensaver: Some(ScreensaverServe {
                settings: &desktop,
                owns_screen: true,
                savers: &savers,
            }),
            ..bench.host()
        };
        let picture = |subject| PreviewSize {
            subject,
            width: 32,
            height: 18,
        };
        let region = ClientRegion::of(window_owner(7), 3);
        let mut out = [0u8; WINDOW_SCREENSAVER_REPLY_MAX];
        assert_eq!(
            host.preview_render_requested(None, 1, region, picture(PreviewSubject::Screensaver(0))),
            Err(Errno::PermissionDenied),
            "a saver's picture is the Settings pane's alone"
        );
        let ask = |host: &mut ShellWindowHost<'_>, subject| {
            host.preview_render_requested(Some(&settings), 1, region, picture(subject))
                .expect("accepted");
        };
        ask(&mut host, PreviewSubject::Screensaver(0));
        assert_eq!(shown(), 0, "nothing was listed");
        host.screensaver_entry(Some(&settings), 1, &mut out);
        ask(&mut host, PreviewSubject::Wallpaper(0));
        assert_eq!(shown(), 0, "a wallpaper's picture says nothing of savers");
        ask(&mut host, PreviewSubject::Screensaver(1));
        ask(&mut host, PreviewSubject::Screensaver(0));
        assert_eq!(shown(), 1, "once for the listing");
        host.screensaver_entry(Some(&settings), 1, &mut out);
        ask(&mut host, PreviewSubject::Screensaver(1));
        assert_eq!(shown(), 2, "and again for the next");
    }

    /// Counts the catalogue's showings it records.
    struct CatalogueAudit(core::sync::atomic::AtomicUsize);

    impl tairix_log::Sink for CatalogueAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            if event.id == crate::saver::SAVER_CATALOGUE_SHOWN {
                self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Counts the reveal refusals it records.
    struct RevealAudit(core::sync::atomic::AtomicUsize);

    impl tairix_log::Sink for RevealAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            if event.id == REVEAL_REFUSED {
                self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Counts the raises, raise refusals and withheld hand-overs it records.
    struct RaiseAudit {
        raised: core::sync::atomic::AtomicUsize,
        refused: core::sync::atomic::AtomicUsize,
        withheld: core::sync::atomic::AtomicUsize,
    }

    impl tairix_log::Sink for RaiseAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            let counter = match event.id {
                WINDOW_RAISED => &self.raised,
                RAISE_REFUSED => &self.refused,
                HAND_OVER_WITHHELD => &self.withheld,
                _ => return,
            };
            counter.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A raise granted, a raise refused for a held seat or for no standing,
    /// and a hand-over that may bring nothing forward, are each on the audit
    /// trail.
    #[test]
    fn a_raise_its_refusals_and_a_withheld_hand_over_are_recorded() {
        static AUDIT: RaiseAudit = RaiseAudit {
            raised: core::sync::atomic::AtomicUsize::new(0),
            refused: core::sync::atomic::AtomicUsize::new(0),
            withheld: core::sync::atomic::AtomicUsize::new(0),
        };
        let count = |counter: &core::sync::atomic::AtomicUsize| {
            counter.load(core::sync::atomic::Ordering::Relaxed)
        };
        let mut bench = HandOverBench::with_resident();
        bench.shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        bench.open(resident(), 5);
        bench.desk.recent.push((resident(), 5));
        bench.open(caller(), 9);
        assert_eq!(
            bench.ask(&HandOverTarget::Bare),
            Ok(HandOverOutcome::Reached)
        );
        assert_eq!(count(&AUDIT.withheld), 1);
        bench.work_in(9);
        assert_eq!(
            bench.ask(&HandOverTarget::Bare),
            Ok(HandOverOutcome::Reached)
        );
        assert_eq!(count(&AUDIT.withheld), 1, "a raise lent is not withheld");

        assert_eq!(bench.host().raise_requested(9), Ok(()));
        assert_eq!(count(&AUDIT.raised), 1);
        bench.host().raise_refused(caller(), 9);
        assert_eq!(count(&AUDIT.refused), 1);
        assert_eq!(bench.host().raise_requested(404), Err(Errno::NotFound));
        assert_eq!(count(&AUDIT.raised), 1, "an unknown window raises nothing");
        bench.seat_held = true;
        assert_eq!(bench.host().raise_requested(9), Err(Errno::SeatBusy));
        assert_eq!(count(&AUDIT.refused), 2);
        assert_eq!(count(&AUDIT.raised), 1, "a refusal is not a raise");
    }

    /// While the seat is held a window's first frame puts it on screen
    /// beneath the window holding the keyboard, which keeps it, and a popup
    /// is refused.
    #[test]
    fn nothing_takes_the_keyboard_while_the_seat_is_held() {
        let mut bench = HandOverBench::new();
        bench.open(caller(), 1);
        assert_eq!(bench.host().focused_window(), Some(1));
        bench.seat_held = true;
        bench.open(caller(), 2);
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let mut host = bench.host();
        assert_eq!(
            host.focused_window(),
            Some(1),
            "the new window took nothing"
        );
        let shown = host.windows.wm_id(2).expect("served");
        assert!(
            host.compositor
                .window(shown)
                .is_some_and(tairix_wm::Window::is_visible),
            "but it is on screen"
        );
        assert_eq!(host.popup_opened(3, 1, 0, 0, &m), Err(Errno::SeatBusy));
        assert_eq!(
            host.pick_requested(1, &tairix_abi::window_ipc::PickPurpose::Open, false),
            Err(Errno::SeatBusy)
        );
        assert_eq!(host.focused_window(), Some(1));
    }

    /// A refused present leaves the window unseen: nothing was drawn, so a
    /// frame taken afterwards carries no pixels of the application's to
    /// announce.
    #[test]
    fn a_refused_present_reports_no_window_shown() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
                .expect("opens");
            // A frame shorter than the mode describes is refused.
            assert!(host.window_presented(1, &m, &[0u8; 4], &whole(&m)).is_err());
        }
        assert_eq!(shown(&mut windows), Vec::<u64>::new());
    }

    /// Damage of the single rectangle `rect`.
    fn one(rect: DamageRect) -> DamageList {
        DamageList::new(&[rect]).expect("a non-empty rectangle")
    }

    /// The windows `windows` reports as newly on screen, in report order.
    fn shown(windows: &mut SessionWindows) -> Vec<u64> {
        on_screen(windows, |_| true).0
    }

    /// Whether a frame reaching the display asks whether the desktop's drawing
    /// has settled; answered unsettled, so nothing is announced.
    fn settle_asked(windows: &mut SessionWindows) -> bool {
        let asked = core::cell::Cell::new(false);
        windows.report_on_screen(
            || {
                asked.set(true);
                false
            },
            |_| true,
            |_| {},
            |_| {},
            |_, _, _| {},
        );
        asked.get()
    }

    /// The same for a frame the desktop's drawing had not settled in.
    fn shown_unsettled(windows: &mut SessionWindows) -> Vec<u64> {
        let mut shown = Vec::new();
        windows.report_on_screen(
            || false,
            |_| true,
            |window| shown.push(window),
            |_| {},
            |_, _, _| {},
        );
        shown
    }

    /// A window at a size state, as [`WINDOW_SIZED`] reports it.
    type Sized = (u64, WindowSizeState, (u32, u32));

    /// What `windows` reports the frame just taken carries — the windows newly
    /// on screen, those wearing a new title, and those at a new size state —
    /// with `visible` saying which windows it composited.
    fn on_screen(
        windows: &mut SessionWindows,
        visible: impl Fn(WindowId) -> bool,
    ) -> (Vec<u64>, Vec<u64>, Vec<Sized>) {
        let (mut shown, mut retitled, mut sized) = (Vec::new(), Vec::new(), Vec::new());
        windows.report_on_screen(
            || true,
            visible,
            |window| shown.push(window),
            |window| retitled.push(window),
            |window, state, extent| sized.push((window, state, extent)),
        );
        (shown, retitled, sized)
    }

    /// Run `act` against a host over `shell`, `compositor` and `windows`.
    fn hosted<R>(
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
        windows: &mut SessionWindows,
        act: impl FnOnce(&mut ShellWindowHost<'_>) -> R,
    ) -> R {
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        act(&mut absent.host(shell, compositor, windows, &mut picker))
    }

    /// A size record reads back from the values its fields render as, and a
    /// record missing a field or carrying a malformed extent reads as none.
    #[test]
    fn a_size_record_reads_back_from_its_rendered_fields() {
        use alloc::string::ToString;

        fn read<'a>(line: &'a [(&str, String)]) -> Option<SizedRecord<'a>> {
            SizedRecord::read(|key| {
                line.iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, value)| value.as_str())
            })
        }

        let record = SizedRecord {
            window: 7,
            state: size_state_name(WindowSizeState::Maximized),
            extent: (1022, 685),
            path: "composited",
        };
        let line: Vec<(&str, String)> = record
            .fields()
            .iter()
            .map(|field| (field.key, field.value.to_string()))
            .collect();
        assert_eq!(read(&line), Some(record));
        for missing in 0..line.len() {
            let mut short = line.clone();
            short.remove(missing);
            assert_eq!(read(&short), None, "without {}", line[missing].0);
        }
        for malformed in ["window", "width", "height"] {
            let bad: Vec<(&str, String)> = line
                .iter()
                .map(|(key, value)| {
                    let value = if *key == malformed {
                        "-1"
                    } else {
                        value.as_str()
                    };
                    (*key, value.to_string())
                })
                .collect();
            assert_eq!(read(&bad), None, "a malformed {malformed}");
        }
    }

    /// A size state is announced by the frame that shows the window at the
    /// extent it was given: once, never while the display still shows the
    /// frame drawn at the old size, and for a burst of changes only the state
    /// the burst ends in.
    #[test]
    fn a_size_state_is_announced_once_the_frame_drawn_for_it_is_on_screen() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let visible = |_| true;
        let present = |host: &mut ShellWindowHost<'_>, (width, height): (u32, u32)| {
            let m = mode(width, height, DisplayFormat::Rgba8888);
            let frame = alloc::vec![0u8; (width as usize) * (height as usize) * 4];
            host.window_presented(3, &m, &frame, &whole(&m))
                .expect("presents");
        };
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            open_one_sized(host, 3, RESIZABLE)
        });
        assert_eq!(on_screen(&mut windows, visible).2, Vec::<Sized>::new());

        let screen = hosted(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_size_state_changed(3, WindowSizeState::Fullscreen)
                .expect("a resizable window may go fullscreen");
            host.compositor.screen_rect()
        });
        let full = (screen.width, screen.height);
        assert_eq!(
            on_screen(&mut windows, visible).2,
            Vec::<Sized>::new(),
            "the display still shows the frame drawn before the change"
        );
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            present(host, full);
        });
        assert_eq!(
            on_screen(&mut windows, visible).2,
            [(3, WindowSizeState::Fullscreen, full)]
        );
        assert_eq!(on_screen(&mut windows, visible).2, Vec::<Sized>::new());

        let restored = hosted(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_size_state_changed(3, WindowSizeState::Maximized)
                .expect("maximizes");
            host.window_size_state_changed(3, WindowSizeState::Restored)
                .expect("restores");
            match host.windows.take_owed_events().last() {
                Some(&WindowEvent::Resized {
                    width_px,
                    height_px,
                    ..
                }) => (width_px, height_px),
                other => panic!("no restored extent owed: {other:?}"),
            }
        });
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            present(host, restored);
        });
        assert_eq!(
            on_screen(&mut windows, visible).2,
            [(3, WindowSizeState::Restored, restored)]
        );
    }

    /// A display holding one frame of its own, which every present is drawn
    /// into where it changed.
    struct DrawnDisplay {
        mode: DisplayMode,
        frame: Vec<u8>,
    }

    impl tairix_display::Presenter for DrawnDisplay {
        fn mode(&self) -> DisplayMode {
            self.mode
        }

        fn ready(&self) -> bool {
            true
        }

        fn present(&mut self, _: &[u8], _: &[DamageRect]) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }

        fn present_drawn(
            &mut self,
            damage: &tairix_geometry::Region,
            draw: &mut tairix_display::DrawInPlace<'_>,
        ) -> Result<(), DriverError> {
            draw(&mut self.frame, self.mode.stride_bytes, damage)
        }

        fn set_power(&mut self, _: DisplayPower) -> Result<(), DriverError> {
            Ok(())
        }
    }

    /// A window promoted to the screen alone has each frame laid straight onto
    /// the display, and reads as it wherever else it is drawn.
    #[test]
    fn a_promoted_windows_present_is_laid_straight_onto_the_display() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let screen = hosted(&mut shell, &mut compositor, &mut windows, |host| {
            open_one_sized(host, 3, RESIZABLE);
            host.window_size_state_changed(3, WindowSizeState::Fullscreen)
                .expect("a resizable window may go fullscreen");
            host.compositor.screen_rect()
        });
        let m = mode(screen.width, screen.height, DisplayFormat::Rgba8888);
        let painted = |pixel: [u8; 4]| pixel.repeat((screen.width * screen.height) as usize);
        let mut display = DrawnDisplay {
            mode: m,
            frame: vec![0; (m.stride_bytes * m.height_px) as usize],
        };
        for pixel in [[10, 20, 30, 255], [200, 100, 50, 255]] {
            hosted(&mut shell, &mut compositor, &mut windows, |host| {
                host.window_presented(3, &m, &painted(pixel), &whole(&m))
            })
            .expect("shown");
            compositor.present(&mut display).expect("presents");
            let wm = windows.records.get(&3).expect("live").wm;
            assert_eq!(
                compositor.presentation(),
                Some(tairix_wm::Presentation::Promoted(wm))
            );
            assert_eq!(display.frame[..4], pixel);
            let [r, g, b, _] = pixel;
            let held = compositor
                .window(wm)
                .and_then(|window| window.content_pixel(7, 5));
            let colour = tairix_wm::Color::rgb(r, g, b).premultiply();
            assert_eq!(held, Some(colour));
            let thumbnail = compositor.window_thumbnail(wm, 4, 3).expect("scaled");
            assert_eq!(thumbnail.get(2, 1), Some(colour));
        }
    }

    /// A frame with nothing to announce asks nothing of the compositor:
    /// `visible` searches its windows, so asking it about every shown window
    /// on every frame made each frame quadratic in the windows open.
    #[test]
    fn a_frame_with_nothing_pending_never_asks_which_windows_are_visible() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            for window in 1..=8 {
                open_one_sized(host, window, RESIZABLE);
            }
        });
        let asked = core::cell::Cell::new(0_u32);
        let visible = |_| {
            asked.set(asked.get() + 1);
            true
        };
        assert_eq!(on_screen(&mut windows, visible).0.len(), 8);
        assert_eq!(on_screen(&mut windows, visible), Default::default());
        assert_eq!(asked.get(), 0, "no window had an announcement pending");

        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_size_state_changed(5, WindowSizeState::Fullscreen)
                .expect("a resizable window may go fullscreen");
        });
        on_screen(&mut windows, visible);
        assert_eq!(asked.get(), 0, "its frame at the new extent is not in yet");
    }

    /// A size state the user chooses from the title bar is announced exactly
    /// as one the application asked for: once, by the frame drawn at the
    /// extent it gave.
    #[test]
    fn a_title_bar_size_toggle_is_announced_like_a_requested_state() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let wm = hosted(&mut shell, &mut compositor, &mut windows, |host| {
            open_one_sized(host, 3, RESIZABLE)
        });
        let work_area = shell.work_area(&compositor);
        let event = window_control_event(
            WindowControlKind::SizeToggle,
            wm,
            work_area,
            &mut shell,
            &mut compositor,
            &mut windows,
        );
        let Some(WindowEvent::Resized {
            width_px,
            height_px,
            state,
            ..
        }) = event
        else {
            panic!("the toggle resized the window: {event:?}");
        };
        assert_eq!(state, WindowSizeState::Maximized);
        let visible = |_| true;
        assert_eq!(on_screen(&mut windows, visible).2, Vec::<Sized>::new());
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            let m = mode(width_px, height_px, DisplayFormat::Rgba8888);
            let frame = alloc::vec![0u8; (width_px as usize) * (height_px as usize) * 4];
            host.window_presented(3, &m, &frame, &whole(&m))
                .expect("presents");
        });
        assert_eq!(
            on_screen(&mut windows, visible).2,
            [(3, WindowSizeState::Maximized, (width_px, height_px))]
        );
    }

    /// A present whose frame does not hold the rows its surface claims refuses
    /// fail-closed instead of indexing out of bounds, and an unknown window is
    /// `NotFound`.
    #[test]
    fn a_present_of_a_short_frame_or_to_an_unknown_window_is_refused() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
            .expect("opens");
        let frame = [0u8; 4 * 4 * 4];
        let full = whole(&m);
        assert_eq!(
            host.window_presented(1, &m, &frame[..8], &full),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            host.window_presented(99, &m, &frame, &full),
            Err(Errno::NotFound)
        );
    }

    /// A window-manager resize the app has not been told about yet must not
    /// refuse the app's next present.
    ///
    /// A resize-grab shrinks the window's frame on every motion and the app
    /// is told once, when the drag settles, so an app draining a backlog of
    /// input presents at the geometry it last knew while the frame is already
    /// smaller. That present is stale, not hostile: the frame is the window
    /// manager's, the pixels are the client's, and the client's frame is what
    /// its buffer is sized from. Refusing it is indistinguishable from a dead
    /// session, which is what an app exits on.
    #[test]
    fn present_survives_a_frame_resize_the_app_has_not_seen() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        let full = whole(&m);
        let frame = [0x40u8; 8 * 8 * 4];
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(window_owner(1), 1, &m, "w", RESIZABLE)
                .expect("opens");
            host.window_presented(1, &m, &frame, &full)
                .expect("the first present lands");
            host.windows.records.get(&1).expect("live").wm
        };
        // One motion of a resize-grab: the frame shrinks below the client
        // geometry the app is still drawing at.
        let outer = compositor.window(wm).expect("live").bounds();
        assert!(compositor.resize_window(
            wm,
            Rect::new(
                outer.origin.x,
                outer.origin.y,
                outer.width - 4,
                outer.height - 4,
            ),
        ));
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (4, 4),
            "the window manager shrank the frame it draws"
        );
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let mut next = frame;
        next[0..4].copy_from_slice(&[0xFF, 0x00, 0x00, 0xFF]);
        host.window_presented(1, &m, &next, &full)
            .expect("a present at the app's own geometry still lands");
        let window = compositor.window(wm).expect("composited");
        assert_eq!(
            window.content_pixel(0, 0),
            Some(Color::rgba(0xFF, 0x00, 0x00, 0xFF).premultiply())
        );
        assert!(
            window.content_pixel(7, 7).is_some() && window.content_pixel(8, 7).is_none(),
            "the content is the geometry the client presented"
        );
    }

    /// What a present marks is what its client named of the window, placed at
    /// the window's content origin, so a decorated window's frame is never
    /// dragged into the damage: all of it for the first, since nothing was
    /// there, and a client naming less than it changed is believed.
    #[test]
    fn a_present_marks_what_its_client_named() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        let named = one(DamageRect {
            x: 5,
            y: 3,
            width_px: 1,
            height_px: 1,
        });
        let mut present = |shell: &mut _, compositor: &mut _, level: u8, damage: &_| {
            hosted(shell, compositor, &mut windows, |host| {
                if level == 0x40 {
                    host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
                        .expect("opens");
                }
                host.window_presented(1, &m, &[level; 8 * 8 * 4], damage)
                    .expect("shown");
                host.windows.records.get(&1).expect("live").wm
            })
        };
        let wm = present(&mut shell, &mut compositor, 0x40, &named);
        let client = compositor.window(wm).expect("composited").client_rect();
        assert_eq!(
            compositor.composite().bounds().intersection(&client),
            client,
            "nothing of the window was there before its first frame"
        );
        present(&mut shell, &mut compositor, 0x80, &named);
        assert_eq!(
            compositor.composite().bounds(),
            Rect::new(client.left() + 5, client.top() + 3, 1, 1),
            "only what it named is recomposed"
        );
    }

    /// A frame not holding every row it claims is refused whole, the window
    /// showing the one before it.
    #[test]
    fn a_refused_present_leaves_the_window_its_pixels() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        let full = whole(&m);
        // One whole frame of a known colour, then one long enough for the
        // first rows but short of the last.
        let landed: Vec<u8> = [0x11u8, 0x22, 0x33, 0xFF].repeat(8 * 8);
        let short = [0xFFu8; 8 * 6 * 4];
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
                .expect("opens");
            host.window_presented(1, &m, &landed, &full)
                .expect("the first present lands");
            assert_eq!(
                host.window_presented(1, &m, &short, &full),
                Err(Errno::OutOfRange)
            );
        }
        let wm = windows.records.get(&1).expect("live").wm;
        let window = compositor.window(wm).expect("composited");
        assert_eq!(
            window.content_pixel(0, 0),
            Some(Color::rgba(0x11, 0x22, 0x33, 0xFF).premultiply()),
            "the frame that had landed"
        );
    }

    /// A close removes the window from the compositor and both maps; a
    /// second close of the same id is a no-op.
    #[test]
    fn close_removes_the_window_and_its_mappings() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
            .expect("opens");
        let wm = host.windows.records.get(&1).expect("live").wm;
        host.window_closed(1);
        assert!(host.windows.is_empty());
        assert_eq!(host.windows.ipc_id(wm), None);
        assert!(host.compositor.window(wm).is_none());
        host.window_closed(1);
        assert!(host.windows.is_empty());
    }

    /// Counts the [`WINDOW_CLOSED`] records naming the application its
    /// manifest attests, keeping the last one's window.
    struct ClosedAudit {
        closed: core::sync::atomic::AtomicUsize,
        last: core::sync::atomic::AtomicU64,
    }

    impl tairix_log::Sink for ClosedAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            let field = |key: &str| {
                event
                    .fields
                    .iter()
                    .find(|field| field.key == key)
                    .map(|field| field.value)
            };
            let Some(FieldValue::UnsignedInt(window)) = field("window") else {
                return;
            };
            if event.id == WINDOW_CLOSED
                && event.message == WINDOW_CLOSED_MESSAGE
                && field("caller") == Some(FieldValue::Str("TextEdit"))
            {
                self.last
                    .store(window, core::sync::atomic::Ordering::Relaxed);
                self.closed
                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// A served window the window manager let go is recorded once, against
    /// the window and its attested application, whether it was a transient or
    /// a top-level window; a window already gone records nothing.
    #[test]
    fn a_served_close_is_recorded_once_the_window_has_left_the_desktop() {
        static AUDIT: ClosedAudit = ClosedAudit {
            closed: core::sync::atomic::AtomicUsize::new(0),
            last: core::sync::atomic::AtomicU64::new(0),
        };
        let closed = || {
            (
                AUDIT.closed.load(core::sync::atomic::Ordering::Relaxed),
                AUDIT.last.load(core::sync::atomic::Ordering::Relaxed),
            )
        };
        let mut shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        let (_, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            let m = mode(4, 4, DisplayFormat::Rgba8888);
            host.popup_opened(3, 1, 0, 0, &m).expect("the popup opens");
            let (popup, owner) = (
                host.windows.wm_id(3).expect("served"),
                host.windows.wm_id(1).expect("served"),
            );
            assert_eq!(closed(), (0, 0), "opening closes nothing");
            host.window_closed(3);
            assert!(host.compositor.window(popup).is_none());
            assert_eq!(closed(), (1, 3));
            host.window_closed(1);
            assert!(host.compositor.window(owner).is_none());
            assert_eq!(closed(), (2, 1));
            host.window_closed(1);
            assert_eq!(
                closed(),
                (2, 1),
                "a window already gone is not closed again"
            );
        });
    }

    /// A teardown bridge cannot reach the preview desk, so every close is
    /// recorded for the serve loop to withdraw that window's previews.
    #[test]
    fn every_close_is_recorded_for_its_previews_to_be_withdrawn() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        for id in [1, 2] {
            host.window_opened(window_owner(1), id, &m, "w", WindowSizing::default())
                .expect("opens");
        }
        host.window_closed(2);
        host.window_closed(1);
        assert_eq!(host.windows.take_closed(), [2, 1]);
        assert!(
            host.windows.take_closed().is_empty(),
            "a close was answered twice"
        );
    }

    /// Run `body` over a host whose every window attests as `TextEdit`, with
    /// window 1 a presented 400×300 top-level window at the cascade's start.
    fn with_owner<R>(
        (shell, compositor, windows): (&mut DesktopShell, &mut Compositor, &mut SessionWindows),
        seat_held: bool,
        body: impl FnOnce(&mut ShellWindowHost<'_>) -> R,
    ) -> R {
        let mut picker = RecordingSlot::default();
        let mut apps = RecordingBar {
            attested: Some(("TextEdit", "/System/Applications/TextEdit.app")),
            ..RecordingBar::default()
        };
        let mut absent = Absent::new();
        let mut host = ShellWindowHost {
            apps: &mut apps,
            seat_held,
            ..absent.host(shell, compositor, windows, &mut picker)
        };
        if host.windows.wm_id(1).is_none() {
            let owner = mode(400, 300, DisplayFormat::Rgba8888);
            host.window_opened(window_owner(1), 1, &owner, "notes.txt", RESIZABLE)
                .expect("the owner opens");
            host.window_presented(1, &owner, &vec![0u8; 400 * 300 * 4], &whole(&owner))
                .expect("and maps");
        }
        body(&mut host)
    }

    fn dialog(owner: u64, (width, height): (u32, u32), modality: DialogModality) -> DialogSpec {
        DialogSpec {
            transient: tairix_window::TransientSpec {
                parent_window_id: owner,
                shm_handle: 0,
                event_endpoint: 0,
                frame_count: 1,
                surface: mode(width, height, DisplayFormat::Rgba8888),
            },
            modality,
            title: tairix_abi::window_ipc::WindowTitle::new("Go to line").expect("a title"),
        }
    }

    fn pointer(window_id: u64, action: PointerAction) -> WindowEvent {
        WindowEvent::Pointer {
            window_id,
            x: 1,
            y: 1,
            action,
            modifiers: tairix_abi::input::Modifiers::default(),
            at_ns: 0,
        }
    }

    const PRESS: PointerAction =
        PointerAction::Pressed(tairix_abi::input::PointerButtonCode::Primary);
    const RELEASE: PointerAction =
        PointerAction::Released(tairix_abi::input::PointerButtonCode::Primary);

    #[test]
    fn a_dialog_is_framed_off_the_taskbar_named_by_its_application_and_over_its_owner() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let spec = dialog(1, (200, 100), DialogModality::OwnerModal);
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(2, true, &spec)
                .expect("the dialog opens");
        });
        let (owner, wm) = (
            windows.wm_id(1).expect("live"),
            windows.wm_id(2).expect("live"),
        );
        let frame = comp.window_frame(wm).expect("framed by the window manager");
        assert_eq!(frame.title_bar().title(), "TextEdit \u{2014} Go to line");
        assert_eq!(
            frame.title_bar().commands(),
            tairix_controls::WindowFrame::dialog()
                .title_bar()
                .commands()
        );
        assert_eq!(comp.window(wm).and_then(Window::parent), Some(owner));
        assert_eq!(
            shell.session().taskbar().tasks().len(),
            1,
            "off the taskbar"
        );
        let client = comp.window_client_rect(wm).expect("client");
        assert_eq!(
            (client.width, client.height),
            (200, 100),
            "its content's size"
        );
        let (over, at) = (
            comp.window(owner).expect("live").bounds(),
            comp.window(wm).expect("live").bounds(),
        );
        let centre = |rect: Rect| {
            (
                i64::from(rect.left()) * 2 + i64::from(rect.width),
                i64::from(rect.top()) * 2 + i64::from(rect.height),
            )
        };
        let (a, b) = (centre(over), centre(at));
        assert!(
            (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1,
            "centred over its owner: {over:?} {at:?}"
        );
        assert_eq!(shell.router().focused(), Some(wm), "the front it earned");
        assert!(windows.take_owed_events().is_empty(), "it fits as asked");
    }

    #[test]
    fn a_dialog_stays_within_the_work_area_and_one_too_big_is_fitted_and_told() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let near_edge = Point::new(560, 380);
        let work_area = shell.work_area(&comp);
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            let owner = host.windows.wm_id(1).expect("live");
            assert!(host.compositor.move_window(owner, near_edge));
            host.dialog_opened(2, true, &dialog(1, (300, 200), DialogModality::Modeless))
                .expect("opens");
            host.dialog_opened(3, true, &dialog(1, (2000, 2000), DialogModality::Modeless))
                .expect("opens too");
        });
        for id in [2, 3] {
            let at = comp
                .window(windows.wm_id(id).expect("live"))
                .expect("live")
                .bounds();
            assert!(
                at.left() >= work_area.left()
                    && at.top() >= work_area.top()
                    && at.right() <= work_area.right()
                    && at.bottom() <= work_area.bottom(),
                "{at:?} within {work_area:?}"
            );
        }
        let fitted = comp
            .window_client_rect(windows.wm_id(3).expect("live"))
            .expect("client");
        assert!(fitted.width < 2000 && fitted.height < 2000);
        assert_eq!(
            windows.take_owed_events(),
            [WindowEvent::Resized {
                window_id: 3,
                width_px: fitted.width,
                height_px: fitted.height,
                state: WindowSizeState::Restored,
            }],
            "only the one too big is told the extent it was given"
        );
    }

    #[test]
    fn an_owner_modal_dialog_holds_its_owner_as_an_alert_does_and_a_modeless_one_nothing() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(2, true, &dialog(1, (200, 100), DialogModality::Modeless))
                .expect("opens");
        });
        let owner = windows.wm_id(1).expect("live");
        assert_eq!(windows.holds.holder(owner), None);
        assert!(windows.admits(&pointer(1, PRESS), || 0));
        assert!(!windows.is_held(1));

        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(3, true, &dialog(1, (200, 100), DialogModality::OwnerModal))
                .expect("opens");
        });
        let modal = windows.wm_id(3).expect("live");
        assert_eq!(windows.holds.holder(owner), Some(modal));
        assert!(windows.is_held(1), "it takes no drop");
        assert!(!windows.admits(&pointer(1, PRESS), || 0));
        assert!(!windows.admits(&pointer(1, PointerAction::Moved), || 0));
        assert!(
            windows.admits(&pointer(1, RELEASE), || 0),
            "a press it already saw still ends"
        );

        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.window_closed(3);
        });
        assert_eq!(windows.holds.holder(owner), None);
        assert!(windows.admits(&pointer(1, PRESS), || 0));
        assert_eq!(
            shell.router().focused(),
            Some(owner),
            "the keyboard goes back to the window it held"
        );
    }

    /// A pick holds only the window that asked for it, as an owner-modal
    /// dialog does: another application's window takes input, raises and
    /// drags while the pick is up, the asking window takes none of them, and
    /// the hold ends with the pick, the keyboard back on the asking window.
    ///
    /// Regression: an open picker held the whole seat, so no other
    /// application could open a menu or be operated until it closed.
    #[test]
    fn a_pick_holds_only_the_window_that_asked() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let shown = comp_window(&mut comp);
        let mut picker = RecordingSlot {
            shows: Some(shown),
            ..RecordingSlot::default()
        };
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut comp, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        for (owner, id, title) in [(1, 1, "paint"), (2, 2, "files")] {
            host.window_opened(window_owner(owner), id, &m, title, WindowSizing::default())
                .expect("opens");
            host.window_presented(id, &m, &vec![0u8; 8 * 8 * 4], &whole(&m))
                .expect("and maps");
        }
        host.pick_requested(1, &PickPurpose::Open, true)
            .expect("accepted");
        let asking = host.windows.wm_id(1).expect("served");
        assert_eq!(host.windows.holder_of(asking), Some(shown));
        assert!(host.windows.is_held(1) && !host.windows.is_held(2));
        assert!(!host.windows.admits(&pointer(1, PRESS), || 0));
        assert!(host.windows.admits(&pointer(2, PRESS), || 0));
        let items = DragItems::new(
            DocumentName::new("a.txt").expect("a valid name"),
            1,
            true,
            [tairix_abi::window_ipc::DragPicture {
                icon: tairix_abi::window_ipc::IconAsset::new("text").expect("a valid id"),
                from: None,
                own: None,
            }],
        )
        .expect("one file");
        assert_eq!(host.raise_requested(1), Err(Errno::SeatBusy));
        assert_eq!(host.drag_requested(1, &items), Err(Errno::SeatBusy));
        assert_eq!(
            host.raise_requested(2),
            Ok(()),
            "the other application comes forward"
        );
        let elsewhere = host.windows.wm_id(2);
        let first = PickId::numbered(1);
        assert_eq!(
            host.windows.release_pick_hold(first, elsewhere),
            None,
            "the keyboard stays where the user took it"
        );
        assert!(!host.windows.is_held(1));
        assert!(host.windows.admits(&pointer(1, PRESS), || 0));
        assert_eq!(
            host.windows.release_pick_hold(first, Some(asking)),
            None,
            "released once"
        );

        // Handed back to a window an alert also holds, the keyboard goes on
        // to the alert.
        host.pick_requested(1, &PickPurpose::Open, true)
            .expect("accepted again");
        let alert = comp_window(host.compositor);
        host.windows.holds.take(asking, alert);
        let second = PickId::numbered(2);
        assert_eq!(
            host.windows.release_pick_hold(second, Some(asking)),
            Some(alert)
        );
        assert_eq!(host.windows.holder_of(asking), Some(alert));
    }

    /// Two windows' picks hold each its own window, and one concluding
    /// releases its hold alone.
    #[test]
    fn each_pick_holds_its_own_window_and_releases_it_alone() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut comp, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        for (owner, id, title) in [(1, 1, "paint"), (2, 2, "files")] {
            host.window_opened(window_owner(owner), id, &m, title, WindowSizing::default())
                .expect("opens");
            host.window_presented(id, &m, &vec![0u8; 8 * 8 * 4], &whole(&m))
                .expect("and maps");
            host.pick_requested(id, &PickPurpose::Open, false)
                .expect("accepted");
        }
        assert!(host.windows.is_held(1) && host.windows.is_held(2));
        let _ = host.windows.release_pick_hold(PickId::numbered(2), None);
        assert!(
            host.windows.is_held(1),
            "the other pick still holds its window"
        );
        assert!(!host.windows.is_held(2));
    }

    /// Counts the picks refused past a bound it records.
    struct PickAudit(core::sync::atomic::AtomicUsize);

    impl tairix_log::Sink for PickAudit {
        fn write_event(&self, event: &tairix_log::Event<'_>) {
            if event.id == PICK_REFUSED {
                self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// A picker with the keyboard holds no other application's window, so the
    /// pick another one asks for opens beside it; only a lock or a system
    /// prompt holding the seat refuses one.
    #[test]
    fn only_a_lock_or_a_prompt_refuses_a_pick() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        for (keyboard, owner, id) in [(true, 1, 1), (false, 2, 2)] {
            picker.keyboard = keyboard;
            let mut absent = Absent::new();
            let mut host = ShellWindowHost {
                seat_held: true,
                ..absent.host(&mut shell, &mut comp, &mut windows, &mut picker)
            };
            host.window_opened(window_owner(owner), id, &m, "w", WindowSizing::default())
                .expect("opens");
            let asked = host.pick_requested(id, &PickPurpose::Open, true);
            if keyboard {
                assert_eq!(asked, Ok(()), "a picker's keyboard refuses no pick");
            } else {
                assert_eq!(asked, Err(Errno::SeatBusy));
            }
        }
        assert_eq!(picker.begun, [1]);
    }

    /// A pick past what the desktop shows together is refused `Busy`: no hold
    /// is taken and the refusal is on the audit trail, as the engine's own
    /// refusals are.
    #[test]
    fn a_pick_past_what_the_desktop_shows_is_refused_and_recorded() {
        static AUDIT: PickAudit = PickAudit(core::sync::atomic::AtomicUsize::new(0));
        let refused = || AUDIT.0.load(core::sync::atomic::Ordering::Relaxed);
        let mut shell = crate::tests::shell_audited(TaskbarConfig::bottom_bar(640, 480), &AUDIT);
        let (_, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot {
            refuse: Some(Errno::Busy),
            ..RecordingSlot::default()
        };
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut comp, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
            .expect("opens");
        assert_eq!(
            host.pick_requested(1, &PickPurpose::Open, true),
            Err(Errno::Busy)
        );
        assert!(host.windows.pick_holds.is_empty());
        assert!(!host.windows.is_held(1));
        assert_eq!(refused(), 1);
        host.pick_refused(window_owner(1), 1, "the window has a pick open");
        assert_eq!(refused(), 2, "the engine's refusals are recorded too");
    }

    /// A pick whose window closed under it leaves no hold behind.
    #[test]
    fn a_pick_hold_ends_with_the_window_it_held() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot {
            shows: Some(comp_window(&mut comp)),
            ..RecordingSlot::default()
        };
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut comp, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 1, &m, "paint", WindowSizing::default())
            .expect("opens");
        host.window_presented(1, &m, &vec![0u8; 8 * 8 * 4], &whole(&m))
            .expect("and maps");
        host.pick_requested(1, &PickPurpose::Open, true)
            .expect("accepted");
        let asking = host.windows.wm_id(1).expect("served");
        host.window_closed(1);
        assert!(host.windows.pick_holds.is_empty());
        assert_eq!(
            host.windows
                .release_pick_hold(PickId::numbered(1), Some(asking)),
            None
        );
    }

    /// A compositor window standing for something that holds a window.
    fn comp_window(compositor: &mut Compositor) -> WindowId {
        compositor.add_window(
            Point::new(0, 0),
            Surface::new(4, 4).expect("a small window"),
        )
    }

    /// A palette or a popup of a held window acts on that window's content,
    /// so the hold covers it too, while the holder itself stays free.
    #[test]
    fn a_hold_covers_the_held_windows_tool_windows() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let tool = tairix_window::ToolSpec {
            transient: tairix_window::TransientSpec {
                parent_window_id: 1,
                shm_handle: 0,
                event_endpoint: 0,
                frame_count: 1,
                surface: mode(80, 60, DisplayFormat::Rgba8888),
            },
            offset_x: 0,
            offset_y: 0,
            carry: None,
            title: tairix_abi::window_ipc::WindowTitle::new("Tools").expect("a title"),
            sizing: WindowSizing::Fixed,
        };
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.tool_opened(2, &tool).expect("a tool window");
            host.dialog_opened(3, true, &dialog(1, (200, 100), DialogModality::OwnerModal))
                .expect("a form");
        });
        let form = windows.wm_id(3).expect("live");
        assert!(windows.is_held(2), "the palette is held with its window");
        assert!(!windows.admits(&pointer(2, PRESS), || u64::MAX));
        assert_eq!(
            windows.holder_of(windows.wm_id(2).expect("live")),
            Some(form)
        );
        assert!(!windows.is_held(3), "the form is not held by itself");
    }

    /// A tool window of window 1, `offset_x` across its client, asking to be
    /// sized as `sizing`.
    fn palette_spec(sizing: WindowSizing, offset_x: i32) -> tairix_window::ToolSpec {
        tairix_window::ToolSpec {
            transient: tairix_window::TransientSpec {
                parent_window_id: 1,
                shm_handle: 0,
                event_endpoint: 0,
                frame_count: 1,
                surface: mode(120, 160, DisplayFormat::Rgba8888),
            },
            offset_x,
            offset_y: 20,
            carry: None,
            title: tairix_abi::window_ipc::WindowTitle::new("Palette").expect("a title"),
            sizing,
        }
    }

    /// The range the resizable palettes of these tests are held within.
    const PALETTE_RANGE: WindowSizing = WindowSizing::Resizable {
        min_width_px: 100,
        min_height_px: 120,
        max_width_px: 160,
        max_height_px: 200,
    };

    /// A tool window that asks to be resizable is resized by its edges, held
    /// to its range and told the size it settles at on its own id, and is
    /// never maximized; a fixed one keeps its size.
    #[test]
    fn a_resizable_tool_window_is_resized_within_its_range_and_never_maximized() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let specs = [
            (2, palette_spec(PALETTE_RANGE, 20)),
            (3, palette_spec(WindowSizing::Fixed, 200)),
        ];
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            for (id, spec) in &specs {
                host.tool_opened(*id, spec).expect("a tool window");
                let surface = spec.transient.surface;
                host.window_presented(*id, &surface, &vec![0u8; 120 * 160 * 4], &whole(&surface))
                    .expect("its content lands");
            }
        });
        let palette = windows.wm_id(2).expect("live");
        let tools = windows.wm_id(3).expect("live");
        for (wm, resizable) in [(palette, true), (tools, false)] {
            let frame = comp.window_frame(wm).expect("framed");
            assert_eq!(
                frame.title_bar().commands(),
                tairix_controls::TitleBarCommands::Tool,
                "Close alone"
            );
            assert_eq!(frame.furniture().resizable, resizable);
            assert!(!frame.maximizes());
            assert_eq!(comp.window_grab_region(wm).is_some(), resizable);
        }
        let release = InputEvent::PointerReleased {
            button: PointerButton::Primary,
        };
        drag_corner(&mut shell, &mut comp, palette, Point::new(60, 60));
        assert_eq!(
            comp.window(palette).expect("live").client_size(),
            (160, 200),
            "held to its range"
        );
        shell.handle(release, &mut comp, 0);
        assert_eq!(
            resize_drag_event(palette, true, &shell, &mut comp, &mut windows),
            Some(WindowEvent::Resized {
                window_id: 2,
                width_px: 160,
                height_px: 200,
                state: WindowSizeState::Restored,
            })
        );
        drag_corner(&mut shell, &mut comp, tools, Point::new(60, 60));
        shell.handle(release, &mut comp, 0);
        assert_eq!(comp.window(tools).expect("live").client_size(), (120, 160));
        let work_area = shell.work_area(&comp);
        assert_eq!(comp.toggle_window_size(palette, work_area), None);
        assert_eq!(
            comp.set_window_size_state(palette, WindowSizeState::Fullscreen, work_area),
            None
        );
    }

    /// A tool window's range is restated as a window's is, holding it inside
    /// the new range, but a restatement never changes its kind.
    #[test]
    fn a_tool_window_s_range_is_restated_but_never_its_kind() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.tool_opened(2, &palette_spec(PALETTE_RANGE, 20))
                .expect("a palette");
            host.tool_opened(3, &palette_spec(WindowSizing::Fixed, 200))
                .expect("a tool box");
            host.windows.take_owed_events();
            let narrower = WindowSizing::Resizable {
                min_width_px: 100,
                min_height_px: 120,
                max_width_px: 110,
                max_height_px: 130,
            };
            assert_eq!(host.window_sizing_changed(2, narrower), Ok(()));
            assert_eq!(
                host.windows.take_owed_events(),
                [WindowEvent::Resized {
                    window_id: 2,
                    width_px: 110,
                    height_px: 130,
                    state: WindowSizeState::Restored,
                }]
            );
            assert_eq!(
                host.window_sizing_changed(3, PALETTE_RANGE),
                Err(Errno::NotSupported)
            );
            assert_eq!(
                host.window_sizing_changed(2, WindowSizing::Fixed),
                Err(Errno::NotSupported)
            );
        });
    }

    #[test]
    fn a_dialog_answers_no_press_until_its_content_has_been_seen_a_moment() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let spec = dialog(1, (200, 100), DialogModality::Modeless);
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(2, true, &spec).expect("opens");
        });
        windows.stamp_dialogs(10);
        assert!(
            !windows.admits(&pointer(2, PRESS), || u64::MAX),
            "nothing shown, nothing armed"
        );
        assert!(windows.admits(&pointer(2, PointerAction::Moved), || 0));
        let surface = spec.transient.surface;
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.window_presented(2, &surface, &vec![0u8; 200 * 100 * 4], &whole(&surface))
                .expect("its content lands");
        });
        windows.stamp_dialogs(1_000);
        windows.stamp_dialogs(9_000_000_000);
        assert!(!windows.admits(&pointer(2, PRESS), || 1_000 + ALERT_ARM_NS - 1));
        assert!(windows.admits(&pointer(2, RELEASE), || 1_000));
        assert!(
            windows.admits(&pointer(2, PRESS), || 1_000 + ALERT_ARM_NS),
            "armed from the frame that first showed it"
        );
        assert!(
            windows.admits(&pointer(1, PRESS), || 0),
            "its owner is free"
        );
    }

    #[test]
    fn a_dialog_that_has_not_earned_the_front_waits_with_its_family() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        let work = with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            let work = mode(640, 480, DisplayFormat::Rgba8888);
            host.window_opened(window_owner(2), 9, &work, "Work", RESIZABLE)
                .expect("opens");
            host.window_presented(9, &work, &vec![0u8; 640 * 480 * 4], &whole(&work))
                .expect("maps");
            host.windows.wm_id(9).expect("live")
        });
        assert!(shell.raise_window(&mut comp, work));
        let focused = shell.router().focused();
        for (id, modality) in [
            (2, DialogModality::Modeless),
            (3, DialogModality::OwnerModal),
        ] {
            with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
                host.dialog_opened(id, false, &dialog(1, (100, 60), modality))
                    .expect("opens");
            });
            let at = comp
                .window(windows.wm_id(id).expect("live"))
                .expect("live")
                .bounds();
            assert_eq!(comp.window_at(at.origin), Some(work), "{modality:?}");
            assert_eq!(shell.router().focused(), focused, "{modality:?}");
        }
    }

    #[test]
    fn a_dialog_grown_past_the_screen_is_fitted_again_and_told() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(2, true, &dialog(1, (200, 100), DialogModality::Modeless))
                .expect("opens");
            host.window_resized(2, &mode(200, 4000, DisplayFormat::Rgba8888), None)
                .expect("resized");
            host.window_resized(2, &mode(220, 120, DisplayFormat::Rgba8888), None)
                .expect("resized again");
        });
        let wm = windows.wm_id(2).expect("live");
        let client = comp.window_client_rect(wm).expect("client");
        assert_eq!(
            (client.width, client.height),
            (220, 120),
            "a size that fits is taken"
        );
        let owed = windows.take_owed_events();
        let [WindowEvent::Resized {
            window_id: 2,
            width_px: 200,
            height_px,
            ..
        }] = owed[..]
        else {
            panic!("only the size past the screen is told: {owed:?}");
        };
        assert!(height_px < 4000);
        let area = shell.work_area(&comp);
        let at = comp.window(wm).expect("live").bounds();
        assert!(at.top() >= area.top() && at.bottom() <= area.bottom());
    }

    #[test]
    fn a_retitled_dialog_goes_on_naming_its_application_first() {
        let (mut shell, mut comp) = desktop();
        let mut windows = SessionWindows::new();
        with_owner((&mut shell, &mut comp, &mut windows), false, |host| {
            host.dialog_opened(2, true, &dialog(1, (200, 100), DialogModality::Modeless))
                .expect("opens");
            host.window_retitled(2, "Unlock the Desktop")
                .expect("retitled");
        });
        let frame = comp
            .window_frame(windows.wm_id(2).expect("live"))
            .expect("framed");
        assert_eq!(
            frame.title_bar().title(),
            "TextEdit \u{2014} Unlock the Desktop"
        );
        assert_eq!(
            shell.session().taskbar().tasks().len(),
            1,
            "a retitle lists nothing"
        );
    }

    #[test]
    fn window_opened_decorates_the_served_window_with_its_title() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(
                window_owner(1),
                3,
                &mode(120, 80, DisplayFormat::Rgba8888),
                "Files",
                WindowSizing::default(),
            )
            .expect("opens");
            host.windows.records.get(&3).expect("live").wm
        };
        // The window manager decorated the served window with its channel
        // title; the app itself drew no chrome.
        let frame = compositor
            .window_frame(wm)
            .expect("the served window is decorated");
        assert_eq!(frame.title_bar().title(), "Files");
        assert!(frame.furniture().movable, "movable by its title bar");
        assert!(
            !frame.furniture().resizable,
            "the served window presents a fixed size"
        );
        // The reserved frame band grows the outer bounds; the client keeps the
        // app's requested content size and never covers the furniture.
        let client = compositor.window_client_rect(wm).expect("client");
        assert_eq!((client.width, client.height), (120, 80));
        let outer = compositor.window(wm).expect("live").bounds();
        assert!(outer.width > client.width && outer.height > client.height);
    }

    #[test]
    fn window_opened_honours_a_resizable_request() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_sized(&mut host, 3, RESIZABLE)
        };
        // The app asked to be resizable, so the window manager decorates it
        // with a resizable frame — its invisible resize edges and a live size
        // toggle. A fixed-size open (asserted separately) gets neither.
        let frame = compositor
            .window_frame(wm)
            .expect("the served window is decorated");
        assert!(frame.furniture().movable, "movable by its title bar");
        assert!(
            frame.furniture().resizable,
            "a resizable-requested window is decorated resizable"
        );
        // And the size toggle now drives a real maximize (a fixed-size window
        // yields nothing): the mechanism is live for the opted-in window.
        let work_area = shell.work_area(&compositor);
        assert!(
            matches!(
                window_control_event(
                    WindowControlKind::SizeToggle,
                    wm,
                    work_area,
                    &mut shell,
                    &mut compositor,
                    &mut windows,
                ),
                Some(WindowEvent::Resized { window_id: 3, .. })
            ),
            "the size toggle maximizes a resizable window and reports the new client size"
        );
    }

    #[test]
    fn an_app_asking_for_fullscreen_is_sized_to_the_screen_and_told_so() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let wm = open_one_sized(&mut host, 3, RESIZABLE);

        host.window_size_state_changed(3, WindowSizeState::Fullscreen)
            .expect("a resizable window may go fullscreen");

        let screen = host.compositor.screen_rect();
        assert_eq!(host.compositor.window(wm).expect("live").bounds(), screen);
        // Fullscreen covers the taskbar band, so it is bigger than the
        // work area a maximize would have taken.
        assert!(host.shell.work_area(host.compositor).height < screen.height);
        // The app learns its new extent and its new state together, on the
        // one `Resized` path every other extent change takes.
        assert_eq!(
            host.windows.take_owed_events(),
            [WindowEvent::Resized {
                window_id: 3,
                width_px: screen.width,
                height_px: screen.height,
                state: WindowSizeState::Fullscreen,
            }]
        );

        // Asking again for the state already in force changes nothing and
        // owes nothing, rather than reporting a resize that did not happen.
        assert_eq!(
            host.window_size_state_changed(3, WindowSizeState::Fullscreen),
            Err(Errno::NotSupported)
        );
        assert!(host.windows.take_owed_events().is_empty());

        // A window this session does not serve is refused by name.
        assert_eq!(
            host.window_size_state_changed(999, WindowSizeState::Fullscreen),
            Err(Errno::NotFound)
        );
    }

    #[test]
    fn a_fixed_size_app_is_refused_fullscreen_and_does_not_move() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let wm = open_one_sized(&mut host, 3, WindowSizing::Fixed);
        let before = host.compositor.window(wm).expect("live").bounds();

        assert_eq!(
            host.window_size_state_changed(3, WindowSizeState::Fullscreen),
            Err(Errno::NotSupported),
            "a window with only the size it was created at has no state to take"
        );
        assert_eq!(host.compositor.window(wm).expect("live").bounds(), before);
        assert!(host.windows.take_owed_events().is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One linear end-to-end drive of all four command controls.
    fn clicking_each_title_bar_control_drives_the_window_lifecycle_end_to_end() {
        use tairix_wm::{InputEvent, InputResponse, PointerButton};

        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();

        // Open a served, decorated window exactly as the serve loop does, and
        // land the first present that puts it on screen.
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_full(&mut host, 7, 480, 320, WindowSizing::default())
        };

        // The screen centre of each command control, read from the same frame
        // and title-bar layout the compositor renders and hit-tests through, so
        // the click lands on the real furniture, never a guessed position.
        let scale = compositor.scale();
        let control_point = |compositor: &Compositor, kind: WindowControlKind| -> Point {
            let bounds = compositor.window(wm).expect("live").bounds();
            let frame = compositor.window_frame(wm).expect("decorated");
            let title_rect = frame.layout(bounds, scale, compositor.theme()).title_bar;
            let layout = frame
                .title_bar()
                .layout(title_rect, scale, compositor.theme());
            let rect = layout
                .controls()
                .iter()
                .find(|(k, _)| *k == kind)
                .expect("the control has a slot")
                .1;
            rect.center()
        };

        // A full primary click at `at`, returning the release outcome — a
        // command control fires on release, exactly as the input router routes
        // it live.
        let click = |shell: &mut DesktopShell,
                     compositor: &mut Compositor,
                     at: Point|
         -> crate::ShellOutcome {
            shell.handle(InputEvent::PointerMoved { to: at }, compositor, 0);
            shell.handle(
                InputEvent::PointerPressed {
                    button: PointerButton::Primary,
                },
                compositor,
                0,
            );
            shell.handle(
                InputEvent::PointerReleased {
                    button: PointerButton::Primary,
                },
                compositor,
                0,
            )
        };

        let work_area = shell.work_area(&compositor);

        // PutToBack: the router classifies the control, and the shared mapping
        // makes it a window-manager-local restack with no app-ward event.
        let at = control_point(&compositor, WindowControlKind::PutToBack);
        let outcome = click(&mut shell, &mut compositor, at);
        assert!(
            matches!(
                outcome,
                crate::ShellOutcome::WindowManager(InputResponse::WindowControl {
                    window,
                    control: WindowControlKind::PutToBack,
                }) if window == wm
            ),
            "the put-to-back control click routes to the window manager: {outcome:?}"
        );
        assert_eq!(
            window_control_event(
                WindowControlKind::PutToBack,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            None
        );

        // SizeToggle: a fixed-size window's band has none, and even routed
        // directly the mapping is a no-op for it.
        let band = compositor.window_frame(wm).expect("decorated").title_bar();
        assert!(band.control(WindowControlKind::SizeToggle).is_none());
        assert_eq!(
            window_control_event(
                WindowControlKind::SizeToggle,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            None,
            "a fixed-size window does not maximize"
        );

        // Close: the app tears down cooperatively — a CloseRequested event, the
        // window still alive until the app acts.
        let at = control_point(&compositor, WindowControlKind::Close);
        let outcome = click(&mut shell, &mut compositor, at);
        assert!(matches!(
            outcome,
            crate::ShellOutcome::WindowManager(InputResponse::WindowControl {
                control: WindowControlKind::Close,
                ..
            })
        ));
        assert_eq!(
            window_control_event(
                WindowControlKind::Close,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            Some(WindowEvent::CloseRequested { window_id: 7 })
        );
        assert!(
            compositor.window(wm).is_some(),
            "close is cooperative: the window manager never destroys it"
        );

        // Minimize (last, since it hides the window): the taskbar entry is
        // marked minimised and the app is told to pause.
        let at = control_point(&compositor, WindowControlKind::Minimize);
        let outcome = click(&mut shell, &mut compositor, at);
        assert!(matches!(
            outcome,
            crate::ShellOutcome::WindowManager(InputResponse::WindowControl {
                control: WindowControlKind::Minimize,
                ..
            })
        ));
        assert_eq!(
            window_control_event(
                WindowControlKind::Minimize,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            Some(WindowEvent::Minimized { window_id: 7 })
        );
        assert!(!compositor.window(wm).expect("live").is_visible());
    }

    /// Open one served window and return its window-channel id → compositor id.
    fn open_one(host: &mut ShellWindowHost<'_>, window_id: u64) -> WindowId {
        open_one_sized(host, window_id, WindowSizing::default())
    }

    /// Open one served window of an explicit client size and sizing contract,
    /// **and land its first present**, so the window is on screen.
    ///
    /// A served window opens off screen and is mapped by its client's first
    /// present, which every application sends the moment it has anything to
    /// show; a gesture test acts on the window that present put in front of
    /// the pointer.
    fn open_one_full(
        host: &mut ShellWindowHost<'_>,
        window_id: u64,
        width: u32,
        height: u32,
        sizing: WindowSizing,
    ) -> WindowId {
        let m = mode(width, height, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), window_id, &m, "app", sizing)
            .expect("opens");
        let frame = alloc::vec![0u8; (width as usize) * (height as usize) * 4];
        host.window_presented(window_id, &m, &frame, &whole(&m))
            .expect("presents");
        host.windows.records.get(&window_id).expect("live").wm
    }

    /// Open one shown served window with an explicit sizing contract.
    fn open_one_sized(
        host: &mut ShellWindowHost<'_>,
        window_id: u64,
        sizing: WindowSizing,
    ) -> WindowId {
        open_one_full(host, window_id, 120, 80, sizing)
    }

    /// A window big enough to overhang its cascade slot is pulled onto the
    /// work area, so every edge the pointer must reach — the resize edges
    /// among them — is on screen and clear of the taskbar.
    ///
    /// The reported defect: on a 640x480 desktop the second cascaded
    /// terminal opened with its right edge past the screen and its bottom
    /// behind the bar, which left the right edge and both bottom corners
    /// unreachable and made diagonal resizing look broken on every window
    /// after the first.
    #[test]
    fn an_opened_window_is_pulled_fully_onto_the_work_area() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            // A client wide and tall enough that even the first cascade slot
            // overhangs the 640x480 work area.
            open_one_full(&mut host, 7, 600, 400, RESIZABLE)
        };
        let work_area = shell.work_area(&compositor);
        let bounds = compositor.window(wm).expect("live").bounds();
        assert_eq!(
            bounds.clamped_onto(work_area),
            bounds,
            "an opened window sits wholly inside the work area"
        );
        // Every band the frame offers starts its own resize-grab *and drags*,
        // which is what the placement is for. Asserting the drag and not only
        // the latch is deliberate: a grab that arms and then refuses every
        // motion is what shipped, and a test that stopped at the latch could
        // not see it.
        for (at, edge, delta) in frame_bands(bounds) {
            let before = compositor.window(wm).expect("live").bounds();
            shell.handle(InputEvent::PointerMoved { to: at }, &mut compositor, 0);
            shell.handle(
                InputEvent::PointerPressed {
                    button: PointerButton::Primary,
                },
                &mut compositor,
                0,
            );
            assert_eq!(
                shell.router().wm().resizing_edge(),
                Some(edge),
                "a press at {at:?} grabs the {edge:?} band"
            );
            shell.handle(
                InputEvent::PointerMoved {
                    to: Point::new(at.x + delta.x, at.y + delta.y),
                },
                &mut compositor,
                0,
            );
            assert_ne!(
                compositor.window(wm).expect("live").bounds(),
                before,
                "and dragging the {edge:?} band moves that edge"
            );
            shell.handle(
                InputEvent::PointerReleased {
                    button: PointerButton::Primary,
                },
                &mut compositor,
                0,
            );
            // Each band is aimed at the rectangle the window *opened* at, so
            // the drag just made is undone before the next one is aimed.
            assert!(compositor.resize_window(wm, bounds));
        }
    }

    /// Where a press grabs each band of a frame at `bounds`, and a drag that
    /// moves that edge: on the band's inward half, since a window flush against
    /// the work area has its outward half over the taskbar or off the screen.
    /// The corners resize both axes at once and are the furthest thing on the
    /// frame from the title bar; the top bands' inward half is the rim above
    /// the title bar.
    fn frame_bands(bounds: Rect) -> [(Point, ResizeEdge, Point); 7] {
        let (left, top) = (bounds.left(), bounds.top());
        let (right, bottom) = (bounds.right() - 1, bounds.bottom() - 1);
        [
            (
                Point::new(right, bottom),
                ResizeEdge::BottomRight,
                Point::new(-24, -18),
            ),
            (
                Point::new(left, bottom),
                ResizeEdge::BottomLeft,
                Point::new(24, -18),
            ),
            (
                Point::new(right, bounds.bottom() - 32),
                ResizeEdge::Right,
                Point::new(-24, 0),
            ),
            (
                Point::new(left + 96, bottom),
                ResizeEdge::Bottom,
                Point::new(0, -18),
            ),
            (
                Point::new(left + 96, top),
                ResizeEdge::Top,
                Point::new(0, 18),
            ),
            (
                Point::new(left, top),
                ResizeEdge::TopLeft,
                Point::new(24, 18),
            ),
            (
                Point::new(right, top),
                ResizeEdge::TopRight,
                Point::new(-24, 18),
            ),
        ]
    }

    /// [`placed_outer`] pins an axis the window is too big for, so a window
    /// larger than the work area shows its top and leading edge — the title
    /// bar and the side the pointer reaches it by — rather than its middle.
    #[test]
    fn placed_outer_pins_an_axis_the_window_cannot_fit() {
        let work_area = Rect::new(0, 0, 640, 435);
        // Fits at its slot: left exactly there.
        assert_eq!(
            placed_outer(0, (200, 120), work_area),
            Rect::new(cascade_origin_for(0).x, cascade_origin_for(0).y, 200, 120)
        );
        // Overhangs: pulled back so the far edges land on the work area's.
        assert_eq!(
            placed_outer(1, (562, 380), work_area),
            Rect::new(640 - 562, 435 - 380, 562, 380)
        );
        // Bigger than the work area in both axes: pinned to its start.
        assert_eq!(
            placed_outer(3, (900, 700), work_area),
            Rect::new(0, 0, 900, 700)
        );
    }

    /// The clamp is a bound, not a placement rule: a window that fits its
    /// cascade slot opens exactly there, so successive opens still step.
    #[test]
    fn a_window_that_fits_its_cascade_slot_opens_there() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let (first, second) = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            (
                open_one_full(&mut host, 7, 200, 120, RESIZABLE),
                open_one_full(&mut host, 9, 200, 120, RESIZABLE),
            )
        };
        assert_eq!(
            compositor.window(first).expect("live").bounds().origin,
            cascade_origin_for(0)
        );
        assert_eq!(
            compositor.window(second).expect("live").bounds().origin,
            cascade_origin_for(1),
            "the cascade still steps for a window that fits"
        );
    }

    #[test]
    fn window_opened_gives_the_window_manager_the_declared_range() {
        // What the app said it needs, honoured by whoever drags the window —
        // never by the app clamping a size it was granted and resizing back,
        // which fights the drag once per pointer sample.
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let (declared, bare) = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            (
                open_one_sized(
                    &mut host,
                    3,
                    WindowSizing::Resizable {
                        min_width_px: 900,
                        min_height_px: 700,
                        max_width_px: 1200,
                        max_height_px: 1000,
                    },
                ),
                open_one_sized(&mut host, 4, RESIZABLE),
            )
        };
        let bounds = compositor
            .window_resize_bounds(declared)
            .expect("decorated");
        assert!(
            bounds.min_width > 900 && bounds.min_height > 700,
            "the floor holds the declared client and the furniture around it, not {bounds:?}"
        );
        assert!(
            bounds.max_width.is_some_and(|width| width > 1200)
                && bounds.max_height.is_some_and(|height| height > 1000),
            "and the ceiling holds the declared client and the same furniture, not {bounds:?}"
        );
        let bare = compositor.window_resize_bounds(bare).expect("decorated");
        assert!(
            bare.min_width < bounds.min_width && bare.min_height < bounds.min_height,
            "a window declaring no minimum of its own is bounded by the furniture alone"
        );
        assert_eq!(
            (bare.max_width, bare.max_height),
            (None, None),
            "and one declaring no maximum is bounded above by nothing"
        );
    }

    #[test]
    fn a_restated_range_replaces_the_declared_one_but_never_the_window_s_kind() {
        // An app whose content constraints move restates its range on the
        // window it already has: without this the window manager goes on
        // enforcing the range of content the app has stopped showing — the
        // defect a board switching to a larger board used to hit. What it
        // may not restate is whether the window is resizable at all, which
        // is what it was decorated for.
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let wm = open_one_sized(&mut host, 3, RESIZABLE);
        assert_eq!(
            host.window_sizing_changed(
                3,
                WindowSizing::Resizable {
                    min_width_px: 300,
                    min_height_px: 200,
                    max_width_px: 800,
                    max_height_px: 600,
                },
            ),
            Ok(())
        );
        // A fixed sizing on a window decorated resizable would leave it with
        // a grabber and no range to drag within, so it is refused whole.
        assert_eq!(
            host.window_sizing_changed(3, WindowSizing::Fixed),
            Err(Errno::NotSupported)
        );
        // And a window the session does not know is not one to bound.
        assert_eq!(
            host.window_sizing_changed(99, RESIZABLE),
            Err(Errno::NotFound)
        );

        let bounds = compositor.window_resize_bounds(wm).expect("decorated");
        assert!(bounds.min_width > 300 && bounds.min_height > 200);
        assert!(
            bounds.max_width.is_some_and(|width| width > 800)
                && bounds.max_height.is_some_and(|height| height > 600),
            "the restated range is the one in force, not the one the create declared"
        );
    }

    /// A resizable, active decoration furniture for a maximizable test window.
    fn resizable_frame() -> tairix_wm::WindowFrame {
        tairix_wm::WindowFrame::new(tairix_wm::WindowFurnitureState {
            activation: tairix_wm::WindowActivationState::Active,
            size: tairix_wm::WindowSizeState::Restored,
            movable: true,
            resizable: true,
            closes: true,
            minimizes: true,
        })
    }

    #[test]
    fn close_control_yields_a_close_request_for_the_owning_window() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let (wm, stray) = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let wm = open_one(&mut host, 7);
            // A compositor window the session does not track (e.g. the taskbar
            // surface): a control press on it routes nowhere.
            let stray = host
                .compositor
                .add_window(Point::new(0, 0), Surface::new(4, 4).expect("surface"));
            (wm, stray)
        };
        let work_area = shell.work_area(&compositor);
        assert_eq!(
            window_control_event(
                WindowControlKind::Close,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            Some(WindowEvent::CloseRequested { window_id: 7 })
        );
        // A non-served window yields nothing to route.
        assert_eq!(
            window_control_event(
                WindowControlKind::Close,
                stray,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            None
        );
    }

    #[test]
    fn a_secondary_close_reaches_only_the_owning_app_and_closes_nothing() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one(&mut host, 7)
        };
        // A session-owned window (the trusted picker, the greeter) is served
        // to no app, so it has nothing to notify.
        let session_owned = shell
            .open_window(
                &mut compositor,
                Point::new(10, 10),
                Surface::new(40, 20).expect("surface"),
                "Picker",
            )
            .expect("a session window");

        assert_eq!(
            window_control_alternate_event(WindowControlKind::Close, wm, &mut windows),
            Some(WindowEvent::AlternateCloseRequested { window_id: 7 })
        );
        assert!(
            windows.worked_in(7),
            "the press on its close control is the user working in the window"
        );
        // The session performs nothing of its own: the window is still open,
        // visible, and where it was.
        assert!(compositor.window(wm).expect("live").is_visible());
        assert!(windows.records.contains_key(&7));
        // Every other control's secondary press means nothing.
        for control in [
            WindowControlKind::Minimize,
            WindowControlKind::PutToBack,
            WindowControlKind::SizeToggle,
        ] {
            assert_eq!(
                window_control_alternate_event(control, wm, &mut windows),
                None,
                "{control:?} has no alternate meaning"
            );
        }
        // A session-owned window's close control leaks no event.
        assert_eq!(
            window_control_alternate_event(WindowControlKind::Close, session_owned, &mut windows),
            None
        );
        assert!(compositor.window(session_owned).expect("live").is_visible());
    }

    /// A validated backdrop-blur request frosts exactly the window it
    /// names, and a window the session has no record of frosts nothing.
    #[test]
    fn backdrop_blur_reaches_the_named_window_only() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let first = open_one(&mut host, 7);
        let second = open_one(&mut host, 8);

        host.backdrop_blur_set(7, 12);
        // No record: the id names no window of this session's, so nothing
        // is frosted rather than guessing which window was meant.
        host.backdrop_blur_set(99, 24);

        assert_eq!(
            host.compositor.window(first).expect("live").blur_radius(),
            12
        );
        assert_eq!(
            host.compositor.window(second).expect("live").blur_radius(),
            0,
            "the sibling window is untouched"
        );

        host.backdrop_blur_set(7, 0);
        assert_eq!(
            host.compositor.window(first).expect("live").blur_radius(),
            0
        );
        assert_eq!(
            host.compositor.window(second).expect("live").blur_radius(),
            0,
            "no app window frosts once the request is withdrawn"
        );

        // The desktop's own bar still frosts: it is floating chrome and asks
        // for a blur for as long as it is on screen.
        let bar = shell
            .presenter()
            .bar_window()
            .expect("the desktop paints its bar");
        assert!(compositor.window(bar).expect("live").blur_radius() > 0);
    }

    #[test]
    fn minimize_control_hides_the_window_and_notifies_the_app() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one(&mut host, 7)
        };
        let work_area = shell.work_area(&compositor);
        assert_eq!(
            window_control_event(
                WindowControlKind::Minimize,
                wm,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            Some(WindowEvent::Minimized { window_id: 7 })
        );
        // The window is hidden and its taskbar entry marked minimised.
        assert!(!compositor.window(wm).expect("live").is_visible());
        let task = shell.tasks().task_for(wm).expect("tracked task");
        assert!(shell.session().taskbar().tasks().is_minimised(task));
    }

    /// Covering the desktop tells each served window on screen, or yet to
    /// present, once — a minimised one already knows — and one opened while
    /// it is covered as it opens; uncovering tells those there are to see, and
    /// one minimised meanwhile hears it only as it comes back.
    #[test]
    fn a_covered_desktop_tells_its_windows_once_and_uncovering_tells_them_again() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        open_one(&mut host, 7);
        let minimised = open_one(&mut host, 8);
        let m = mode(40, 30, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 9, &m, "app", WindowSizing::default())
            .expect("opens unpresented");
        minimize(&mut host, minimised);
        // What the opens owed is not this test's.
        let _ = host.windows.take_owed_events();
        let told = |window_id, shown| WindowEvent::Shown { window_id, shown };
        assert_eq!(host.windows.follow_shown(true, host.compositor), []);
        assert_eq!(
            host.windows.follow_shown(false, host.compositor),
            [told(7, false), told(9, false)]
        );
        assert_eq!(host.windows.follow_shown(false, host.compositor), []);
        host.window_opened(window_owner(1), 10, &m, "app", WindowSizing::default())
            .expect("opens while covered");
        assert_eq!(
            host.windows.follow_shown(false, host.compositor),
            [told(10, false)]
        );
        let presented = open_one(&mut host, 11);
        let _ = host.windows.take_owed_events();
        minimize(&mut host, presented);
        assert_eq!(
            host.windows.follow_shown(true, host.compositor),
            [told(7, true), told(9, true), told(10, true)],
            "neither minimised window is told it is shown"
        );
        for (wm, window_id) in [(presented, 11), (minimised, 8)] {
            assert!(host.shell.raise_window(host.compositor, wm));
            assert_eq!(
                host.windows.follow_shown(true, host.compositor),
                [told(window_id, true)]
            );
        }
    }

    /// Press window `wm`'s minimise control.
    fn minimize(host: &mut ShellWindowHost<'_>, wm: WindowId) {
        let work_area = host.shell.work_area(host.compositor);
        let told = window_control_event(
            WindowControlKind::Minimize,
            wm,
            work_area,
            host.shell,
            host.compositor,
            host.windows,
        );
        assert!(matches!(told, Some(WindowEvent::Minimized { .. })));
    }

    /// A window that comes back behind a dialog of its own, which takes the
    /// keyboard, is told it is on show again all the same, and so is the dialog
    /// that left with it. A size the screen's change gives it meanwhile does not
    /// bring it back.
    #[test]
    fn a_minimised_window_is_told_it_is_back_whoever_has_the_keyboard() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let owner = open_one(&mut host, 1);
        host.dialog_opened(2, true, &dialog(1, (100, 60), DialogModality::OwnerModal))
            .expect("opens");
        let m = mode(100, 60, DisplayFormat::Rgba8888);
        let frame = alloc::vec![0u8; 100 * 60 * 4];
        host.window_presented(2, &m, &frame, &whole(&m))
            .expect("presents");
        let sheet = host.windows.wm_id(2).expect("live");
        let _ = host.windows.follow_shown(true, host.compositor);
        let told = |window_id, shown| WindowEvent::Shown { window_id, shown };

        minimize(&mut host, owner);
        assert_eq!(
            host.windows.follow_shown(true, host.compositor),
            [told(2, false)],
            "the window was told as it was minimised"
        );
        let work_area = host.shell.work_area(host.compositor);
        let _ = host.compositor.refit_windows(work_area);
        assert_eq!(host.windows.follow_shown(true, host.compositor), []);

        // A dialog opened meanwhile waits with its owner, and is told so before it draws.
        host.dialog_opened(3, true, &dialog(1, (100, 60), DialogModality::Modeless))
            .expect("opens");
        assert_eq!(
            host.windows.follow_shown(true, host.compositor),
            [told(3, false)]
        );

        assert!(host.shell.raise_window(host.compositor, owner));
        assert_eq!(host.shell.router().focused(), Some(sheet));
        assert_eq!(
            host.windows.follow_shown(true, host.compositor),
            [told(1, true), told(2, true), told(3, true)]
        );
    }

    #[test]
    fn put_to_back_restacks_and_the_window_is_told_its_new_place() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let (front, _back) = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let back = open_one(&mut host, 7);
            let front = open_one(&mut host, 9);
            (front, back)
        };
        // The two cascaded windows overlap; the later one is on top.
        let overlap = Point::new(90, 88);
        assert_eq!(compositor.window_at(overlap), Some(front));
        let work_area = shell.work_area(&compositor);
        windows.owe_restacks(&compositor);
        let _ = windows.take_owed_events();
        assert_eq!(
            window_control_event(
                WindowControlKind::PutToBack,
                front,
                work_area,
                &mut shell,
                &mut compositor,
                &mut windows,
            ),
            None,
            "the control asks the application nothing"
        );
        assert_ne!(
            compositor.window_at(overlap),
            Some(front),
            "the window was sent to the back"
        );
        windows.owe_restacks(&compositor);
        assert!(
            windows
                .take_owed_events()
                .contains(&WindowEvent::Restacked {
                    window_id: 9,
                    depth: 1,
                    moved: true,
                }),
            "where it went is told as the next walk of the stack finds it"
        );
    }

    #[test]
    fn size_toggle_maximizes_then_restores_and_reports_the_new_client_size() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one(&mut host, 7)
        };
        assert!(compositor.set_window_frame(wm, resizable_frame()));
        let work_area = shell.work_area(&compositor);

        // Maximize: the reported client size matches the compositor's, the
        // window records the maximized state, and it never covers the taskbar
        // (its outer bounds fill the work area, not the whole screen).
        let event = window_control_event(
            WindowControlKind::SizeToggle,
            wm,
            work_area,
            &mut shell,
            &mut compositor,
            &mut windows,
        );
        let client = compositor.window_client_rect(wm).expect("client");
        assert_eq!(
            event,
            Some(WindowEvent::Resized {
                window_id: 7,
                width_px: client.width,
                height_px: client.height,
                state: tairix_wm::WindowSizeState::Maximized,
            })
        );
        assert_eq!(
            compositor.window(wm).expect("live").size_state(),
            tairix_wm::WindowSizeState::Maximized
        );
        assert_eq!(compositor.window(wm).expect("live").bounds(), work_area);
        assert!(work_area.height < compositor.screen_rect().height);

        // Restore: a second toggle reports the restored client size.
        let event = window_control_event(
            WindowControlKind::SizeToggle,
            wm,
            work_area,
            &mut shell,
            &mut compositor,
            &mut windows,
        );
        let restored = compositor.window_client_rect(wm).expect("client");
        assert_eq!(
            event,
            Some(WindowEvent::Resized {
                window_id: 7,
                width_px: restored.width,
                height_px: restored.height,
                state: tairix_wm::WindowSizeState::Restored,
            })
        );
        assert_eq!(
            compositor.window(wm).expect("live").size_state(),
            tairix_wm::WindowSizeState::Restored
        );
    }

    /// A maximized window `wm` over the work area, opened with a resizable
    /// frame in `windows` as served window 7.
    fn maximized_served(
        shell: &mut DesktopShell,
        compositor: &mut Compositor,
        windows: &mut SessionWindows,
    ) -> WindowId {
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut *shell, &mut *compositor, &mut *windows, &mut picker);
            open_one(&mut host, 7)
        };
        assert!(compositor.set_window_frame(wm, resizable_frame()));
        let work_area = shell.work_area(compositor);
        window_control_event(
            WindowControlKind::SizeToggle,
            wm,
            work_area,
            shell,
            compositor,
            windows,
        )
        .expect("maximized");
        wm
    }

    /// The reported defect: a maximized window dragged smaller snapped back
    /// to fill the work area when the button came up, because the release
    /// held it to the range a maximized window is sized by.
    #[test]
    fn a_maximized_window_dragged_smaller_settles_at_the_dragged_size() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let wm = maximized_served(&mut shell, &mut compositor, &mut windows);
        let full = compositor.window(wm).expect("live").bounds();

        drag_corner(&mut shell, &mut compositor, wm, Point::new(-80, -60));
        shell.handle(
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        let event = resize_drag_event(wm, true, &shell, &mut compositor, &mut windows);
        let dragged = Rect::new(full.left(), full.top(), full.width - 80, full.height - 60);
        assert_eq!(compositor.window(wm).expect("live").bounds(), dragged);
        let client = compositor.window_client_rect(wm).expect("client");
        assert_eq!(
            event,
            Some(WindowEvent::Resized {
                window_id: 7,
                width_px: client.width,
                height_px: client.height,
                state: tairix_wm::WindowSizeState::Restored,
            })
        );
    }

    /// A maximized window dragged by its title bar keeps its size, and its
    /// app is told it is restored, so it never believes it still fills the
    /// work area.
    #[test]
    fn a_maximized_window_dragged_by_its_bar_tells_its_app_it_is_restored() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let wm = maximized_served(&mut shell, &mut compositor, &mut windows);
        let full = compositor.window(wm).expect("live").bounds();
        let client = compositor.window_client_rect(wm).expect("client");
        let bar = Point::new(
            i32::midpoint(full.left(), full.right()),
            i32::midpoint(full.top(), client.top()),
        );
        shell.handle(InputEvent::PointerMoved { to: bar }, &mut compositor, 0);
        shell.handle(
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        let outcome = shell.handle(
            InputEvent::PointerMoved {
                to: Point::new(bar.x + 40, bar.y + 30),
            },
            &mut compositor,
            0,
        );
        assert_eq!(
            outcome,
            crate::ShellOutcome::WindowManager(InputResponse::Unmaximized { window: wm })
        );
        assert_eq!(
            settled_size_event(wm, &compositor, &mut windows),
            Some(WindowEvent::Resized {
                window_id: 7,
                width_px: client.width,
                height_px: client.height,
                state: tairix_wm::WindowSizeState::Restored,
            })
        );
    }

    #[test]
    fn window_resized_moves_the_compositor_client_geometry() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let wm = open_one(&mut host, 7);
        // A resize moves the client geometry the compositor draws and lays
        // furniture out from; the app's pixels follow with its next present.
        host.window_resized(7, &mode(200, 150, DisplayFormat::Rgba8888), None)
            .expect("resizes");
        let size = host.compositor.window(wm).expect("live").client_size();
        assert_eq!(size, (200, 150));
        // An unknown window is refused.
        assert_eq!(
            host.window_resized(99, &mode(10, 10, DisplayFormat::Rgba8888), None),
            Err(Errno::NotFound)
        );
    }

    /// A refused resize takes on neither its geometry nor its view: a refused
    /// size leaves the window viewless, and a view the compositor cannot hold
    /// puts back the geometry the window had.
    #[test]
    fn a_refused_resize_takes_on_neither_its_size_nor_its_view() {
        use tairix_abi::window_ipc::ViewFilter;
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let wm = open_one(&mut host, 7);
        let held = host.compositor.window(wm).expect("live").client_size();
        let view = |width_px, height_px| WindowView {
            width_px,
            height_px,
            placement: DamageRect {
                x: 0,
                y: 0,
                width_px: 8,
                height_px: 4,
            },
            filter: ViewFilter::Sharp,
        };
        assert_eq!(
            host.window_resized(7, &mode(0, 150, DisplayFormat::Rgba8888), Some(&view(4, 2))),
            Err(Errno::LengthOutOfRange)
        );
        let rows = mode(4, 2, DisplayFormat::Rgba8888);
        assert_eq!(
            host.compositor
                .present_window_view(wm, &rows, &[0; 4 * 2 * 4], &whole(&rows)),
            Err(Errno::NotFound),
            "a refused resize carried no view in"
        );
        assert_eq!(
            host.window_resized(
                7,
                &mode(200, 150, DisplayFormat::Rgba8888),
                Some(&view(u32::MAX, u32::MAX))
            ),
            Err(Errno::OutOfMemory)
        );
        assert_eq!(
            host.compositor.window(wm).expect("live").client_size(),
            held
        );
    }

    /// A live resize-grab owns the window's geometry, so the size the app
    /// re-mapped at is accepted without moving it: the drag recomputes the
    /// outer rectangle from the pointer every sample, and adopting the app's
    /// size instead would set the window back to wherever the app had got to
    /// and the two would fight once per sample.
    #[test]
    fn a_live_resize_grab_keeps_the_geometry_the_drag_set() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let wm =
            crate::tests::with_window_host(&mut shell, &mut compositor, &mut windows, |host| {
                open_one_full(host, 7, 200, 120, RESIZABLE)
            });
        // Grab the bottom-right corner and drag it out.
        let bounds = compositor.window(wm).expect("live").bounds();
        let corner = Point::new(bounds.right() - 1, bounds.bottom() - 1);
        shell.handle(InputEvent::PointerMoved { to: corner }, &mut compositor, 0);
        shell.handle(
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        shell.handle(
            InputEvent::PointerMoved {
                to: Point::new(corner.x + 40, corner.y + 30),
            },
            &mut compositor,
            0,
        );
        let dragged = compositor.window(wm).expect("live").client_size();
        assert_eq!(dragged, (240, 150), "the drag set the client extent");

        // The app catches up a sample late: its re-map is accepted, and the
        // geometry stays the drag's.
        crate::tests::with_window_host(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_resized(7, &mode(220, 135, DisplayFormat::Rgba8888), None)
                .expect("accepted");
        });
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            dragged,
            "a stale re-map never pulls the window back"
        );

        // Once the grab ends the app's own size moves the window again.
        shell.handle(
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        crate::tests::with_window_host(&mut shell, &mut compositor, &mut windows, |host| {
            host.window_resized(7, &mode(240, 150, DisplayFormat::Rgba8888), None)
                .expect("resizes");
        });
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (240, 150)
        );

        // Nor do frames the app says are of a size passed over, grab or none.
        crate::tests::with_window_host(&mut shell, &mut compositor, &mut windows, |host| {
            assert_eq!(host.window_reframed(7, None), Ok(()));
            assert_eq!(host.window_reframed(99, None), Err(Errno::NotFound));
        });
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (240, 150)
        );
    }

    /// A resizable range whose one bound is a height ceiling.
    const fn height_ceiling(max_height_px: u32) -> WindowSizing {
        WindowSizing::Resizable {
            min_width_px: 0,
            min_height_px: 0,
            max_width_px: 0,
            max_height_px,
        }
    }

    /// A range the app restates binds the window as it stands: content that
    /// shrank beneath its window has the window brought inside the range and
    /// the app told so, with no resize of its own to fight a drag with.
    #[test]
    fn a_restated_ceiling_brings_the_window_inside_it_at_once() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let wm = open_one_full(&mut host, 7, 200, 120, RESIZABLE);
            host.windows.take_owed_events();
            assert_eq!(host.window_sizing_changed(7, height_ceiling(100)), Ok(()));
            assert_eq!(
                host.windows.take_owed_events(),
                [WindowEvent::Resized {
                    window_id: 7,
                    width_px: 200,
                    height_px: 100,
                    state: WindowSizeState::Restored,
                }]
            );
            assert_eq!(host.window_sizing_changed(7, height_ceiling(100)), Ok(()));
            assert!(
                host.windows.take_owed_events().is_empty(),
                "a window already inside its range owes its app nothing"
            );
            wm
        };
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (200, 100)
        );
    }

    /// Press the bottom-right corner of `wm` and drag it `by` that far.
    fn drag_corner(shell: &mut DesktopShell, compositor: &mut Compositor, wm: WindowId, by: Point) {
        let bounds = compositor.window(wm).expect("live").bounds();
        let corner = Point::new(bounds.right() - 1, bounds.bottom() - 1);
        shell.handle(InputEvent::PointerMoved { to: corner }, compositor, 0);
        shell.handle(
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            compositor,
            0,
        );
        shell.handle(
            InputEvent::PointerMoved {
                to: Point::new(corner.x + by.x, corner.y + by.y),
            },
            compositor,
            0,
        );
    }

    /// A range restated during a drag binds that drag at once, from where the
    /// pointer rests: a lowered ceiling brings the window down and tells its
    /// app, with no blank band left under shrunken content until the release.
    #[test]
    fn a_ceiling_lowered_during_a_drag_binds_the_drag_at_once() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_full(&mut host, 7, 200, 120, RESIZABLE)
        };
        drag_corner(&mut shell, &mut compositor, wm, Point::new(40, -30));
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (240, 90)
        );
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.windows.take_owed_events();
            assert_eq!(host.window_sizing_changed(7, height_ceiling(60)), Ok(()));
            assert_eq!(
                host.windows.take_owed_events(),
                [WindowEvent::Resized {
                    window_id: 7,
                    width_px: 240,
                    height_px: 60,
                    state: WindowSizeState::Restored,
                }],
                "the drag is held to the ceiling and the app told at once"
            );
            assert_eq!(
                host.window_sizing_changed(7, height_ceiling(60)),
                Ok(()),
                "the same range again"
            );
            assert!(
                host.windows.take_owed_events().is_empty(),
                "a range that leaves the drag where it is owes nothing"
            );
        }
        shell.handle(
            InputEvent::PointerMoved {
                to: Point::new(400, 400),
            },
            &mut compositor,
            0,
        );
        assert_eq!(
            compositor.window(wm).expect("live").client_size().1,
            60,
            "the next sample is held to the restated ceiling too"
        );
    }

    /// The shape the file manager restates as it is narrowed: content that
    /// grows taller as the window narrows raises the ceiling mid-drag, and the
    /// same drag then takes the window as tall as the pointer asks.
    #[test]
    fn a_ceiling_raised_during_a_drag_lets_the_same_drag_grow_the_window() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let wm = open_one_full(&mut host, 7, 200, 120, RESIZABLE);
            assert_eq!(host.window_sizing_changed(7, height_ceiling(120)), Ok(()));
            wm
        };
        drag_corner(&mut shell, &mut compositor, wm, Point::new(-40, 100));
        assert_eq!(
            compositor.window(wm).expect("live").client_size(),
            (160, 120),
            "the old ceiling stops the drag"
        );
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.windows.take_owed_events();
            assert_eq!(host.window_sizing_changed(7, height_ceiling(200)), Ok(()));
            assert_eq!(
                host.windows.take_owed_events(),
                [WindowEvent::Resized {
                    window_id: 7,
                    width_px: 160,
                    height_px: 200,
                    state: WindowSizeState::Restored,
                }],
                "the window follows the pointer up to the raised ceiling"
            );
        }
        let released = shell.handle(
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        assert_eq!(
            released,
            crate::ShellOutcome::WindowManager(tairix_wm::InputResponse::ResizeEnded {
                window: wm
            })
        );
        assert_eq!(
            resize_drag_event(wm, true, &shell, &mut compositor, &mut windows),
            Some(WindowEvent::Resized {
                window_id: 7,
                width_px: 160,
                height_px: 200,
                state: WindowSizeState::Restored,
            }),
            "the drag settles where the live range left it"
        );
    }

    /// An interactive resize is announced by the frame that shows the window at
    /// the size the drag settled on, exactly as a size state is; the samples
    /// before the release announce nothing.
    #[test]
    fn a_resize_drag_is_announced_once_the_frame_at_its_settled_size_is_on_screen() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let wm = hosted(&mut shell, &mut compositor, &mut windows, |host| {
            open_one_full(host, 7, 200, 120, RESIZABLE)
        });
        let visible = |_| true;
        assert_eq!(on_screen(&mut windows, visible).0, [7]);

        drag_corner(&mut shell, &mut compositor, wm, Point::new(40, -30));
        let _ = resize_drag_event(wm, false, &shell, &mut compositor, &mut windows);
        assert_eq!(on_screen(&mut windows, visible).2, Vec::<Sized>::new());

        shell.handle(
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            },
            &mut compositor,
            0,
        );
        let _ = resize_drag_event(wm, true, &shell, &mut compositor, &mut windows);
        assert_eq!(
            on_screen(&mut windows, visible).2,
            Vec::<Sized>::new(),
            "the display still shows the frame drawn at the old size"
        );
        hosted(&mut shell, &mut compositor, &mut windows, |host| {
            let m = mode(240, 90, DisplayFormat::Rgba8888);
            let frame = alloc::vec![0u8; 240 * 90 * 4];
            host.window_presented(7, &m, &frame, &whole(&m))
                .expect("presents");
        });
        assert_eq!(
            on_screen(&mut windows, visible).2,
            [(7, WindowSizeState::Restored, (240, 90))]
        );
    }

    #[test]
    fn window_retitled_moves_the_chrome_and_the_taskbar_label_together() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let wm = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            let wm = open_one(&mut host, 7);
            host.window_retitled(7, "Files - Documents")
                .expect("the owner retitles");
            // An unknown window is refused and changes nothing.
            assert_eq!(host.window_retitled(99, "ghost"), Err(Errno::NotFound));
            wm
        };
        let title = compositor
            .window(wm)
            .expect("live")
            .frame()
            .expect("decorated")
            .title_bar()
            .title();
        assert_eq!(title, "Files - Documents");
        let labels: alloc::vec::Vec<&str> = shell
            .session()
            .taskbar()
            .tasks()
            .entries()
            .iter()
            .map(|entry| entry.title.as_str())
            .collect();
        assert_eq!(labels, ["Files - Documents"]);
    }

    /// What the frame just taken carries, judged against what the compositor
    /// actually shows.
    fn composited(windows: &mut SessionWindows, compositor: &Compositor) -> (Vec<u64>, Vec<u64>) {
        let (shown, retitled, _) = on_screen(windows, |wm| {
            compositor
                .window(wm)
                .is_some_and(tairix_wm::Window::is_visible)
        });
        (shown, retitled)
    }

    /// A retitle of a window already on screen is announced by the frame that
    /// carries it — once however many retitles it folds, and only while the
    /// window is composited — while a retitle before a first frame, or before
    /// the frame that shows the window afresh, is covered by that frame's own
    /// witness.
    #[test]
    fn a_retitle_is_announced_once_by_the_frame_that_shows_it() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(4, 4, DisplayFormat::Rgba8888);
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        host.window_opened(window_owner(1), 1, &m, "opened", WindowSizing::default())
            .expect("opens");
        host.window_retitled(1, "before").expect("retitles");
        host.window_presented(1, &m, &[0u8; 4 * 4 * 4], &whole(&m))
            .expect("presents");
        let wm = host.windows.records.get(&1).expect("live").wm;
        assert_eq!(
            composited(host.windows, host.compositor),
            (alloc::vec![1], Vec::new()),
            "the first frame speaks for the title it opened with"
        );

        host.window_retitled(1, "after").expect("retitles");
        host.window_retitled(1, "again").expect("retitles");
        assert!(host.compositor.set_visible(wm, false));
        assert_eq!(
            composited(host.windows, host.compositor),
            (Vec::new(), Vec::new()),
            "a hidden window's title bar is not on screen"
        );
        assert!(host.compositor.set_visible(wm, true));
        assert_eq!(
            composited(host.windows, host.compositor),
            (Vec::new(), alloc::vec![1])
        );
        assert_eq!(
            composited(host.windows, host.compositor),
            (Vec::new(), Vec::new()),
            "one announcement per retitle carried"
        );

        host.window_retitled(1, "released").expect("retitles");
        host.windows.content_released(1);
        host.window_presented(1, &m, &[0u8; 4 * 4 * 4], &whole(&m))
            .expect("presents");
        assert_eq!(
            composited(host.windows, host.compositor),
            (alloc::vec![1], Vec::new()),
            "a frame showing the window afresh carries its title too"
        );
        assert_eq!(
            composited(host.windows, host.compositor),
            (Vec::new(), Vec::new())
        );
    }

    /// The bridge forwards a validated pick request to the slot and
    /// aborts the window's pick when the window closes.
    #[test]
    fn pick_requests_and_closures_reach_the_picker_slot() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
        let m = mode(8, 8, DisplayFormat::Rgba8888);
        host.window_opened(window_owner(1), 1, &m, "w", WindowSizing::default())
            .expect("opens");
        host.pick_requested(1, &PickPurpose::Open, true)
            .expect("slot accepts");
        host.window_closed(1);
        assert_eq!(picker.begun, alloc::vec![1]);
        assert_eq!(picker.aborted, alloc::vec![1]);
    }

    /// The bridge answers the catalog from the host's own listing and
    /// relays a render request to it; the engine has already checked the
    /// window and refused a duplicate.
    #[test]
    fn the_wallpaper_catalog_and_a_render_reach_the_gallery() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut gallery = RecordingGallery {
            catalog: alloc::vec![WallpaperName {
                category: String::from("TAIRiX"),
                file: String::from("a.jpg"),
            }],
            rendered: alloc::vec::Vec::new(),
        };
        let mut absent = Absent::new();
        let mut host = ShellWindowHost {
            wallpapers: &mut gallery,
            ..absent.host(&mut shell, &mut compositor, &mut windows, &mut picker)
        };
        assert_eq!(host.wallpaper_catalog().len(), 1);
        assert_eq!(host.wallpaper_catalog()[0].file, "a.jpg");
        let request = PreviewSize {
            subject: PreviewSubject::Wallpaper(0),
            width: 64,
            height: 36,
        };
        host.preview_render_requested(None, 7, ClientRegion::of(window_owner(7), 0x99), request)
            .expect("the gallery accepts");
        assert_eq!(gallery.rendered, alloc::vec![(7, request)]);
    }

    /// A host that lists no store offers nothing and renders nothing,
    /// rather than refusing the query: a desktop with no shipped pictures
    /// is an honest answer, not an error.
    #[test]
    fn a_desktop_with_no_store_offers_an_empty_catalog() {
        let (mut shell, mut compositor) = desktop();
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let mut absent = Absent::new();
        let mut host = ShellWindowHost {
            wallpapers: &mut NoStore,
            ..absent.host(&mut shell, &mut compositor, &mut windows, &mut picker)
        };
        assert!(host.wallpaper_catalog().is_empty());
        let request = PreviewSize {
            subject: PreviewSubject::Wallpaper(0),
            width: 64,
            height: 36,
        };
        assert_eq!(
            host.preview_render_requested(
                None,
                7,
                ClientRegion::of(window_owner(7), 0x99),
                request
            ),
            Err(Errno::NotFound)
        );
    }

    #[test]
    fn trimming_caches_releases_only_the_served_windows_nobody_can_see() {
        // The desktop's whole answer to a deepened band, driven end to end:
        // a hidden served window gives its pixels back and its client is told
        // it may let go too, while every visible window, at every band, and the
        // bar the session paints itself keep theirs.
        static PRESSURE: ReportedPressure = ReportedPressure::unknown();
        PRESSURE.report(PressureBand::Normal);
        let (mut shell, mut compositor) = crate::tests::desktop_over(
            TaskbarConfig::bottom_bar(640, 480),
            mode(640, 480, DisplayFormat::Rgba8888),
            &PRESSURE,
        );
        shell.present(&mut compositor);
        let bar = shell.presenter().bar_window().expect("the bar is painted");

        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let (front, background, hidden) = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            (
                open_one_sized(&mut host, 1, WindowSizing::default()),
                open_one_sized(&mut host, 2, WindowSizing::default()),
                open_one_sized(&mut host, 3, WindowSizing::default()),
            )
        };
        assert!(compositor.set_visible(hidden, false));
        let _ = compositor.pending_redraws();

        let held = |c: &Compositor, id| c.window(id).expect("window").has_content();

        // Normal: the desktop gives nothing back.
        assert_eq!(shell.trim_caches(&mut compositor), 0);
        assert!(held(&compositor, front));
        assert!(held(&compositor, background));
        assert!(held(&compositor, hidden));

        // Mild: only what nobody is looking at — and it is *not* asked to
        // present again. Asking would have the client establish the buffer
        // the release just freed, for pixels nobody can see: the release
        // would free nothing and cost a repaint per hidden window, under
        // pressure. What it gets instead is the news that it may let go of
        // its own two copies as well.
        PRESSURE.report(PressureBand::Mild);
        assert!(shell.trim_caches(&mut compositor) > 0);
        assert!(held(&compositor, front));
        assert!(held(&compositor, background));
        assert!(!held(&compositor, hidden));
        assert_eq!(
            compositor.pending_redraws(),
            alloc::vec![],
            "a window nobody can see is not asked to present"
        );
        assert_eq!(compositor.take_released_notices(), alloc::vec![hidden]);

        // Showing it again is what asks: the window has nothing to draw, so
        // the request goes out at the moment it can be seen.
        assert!(compositor.set_visible(hidden, true));
        assert_eq!(compositor.pending_redraws(), alloc::vec![hidden]);

        // Critical: still nothing visible, and never the bar the session
        // paints itself. A visible window's present would establish the same
        // buffer again at once, so releasing one recovers nothing.
        PRESSURE.report(PressureBand::Critical);
        let _ = shell.trim_caches(&mut compositor);
        assert!(held(&compositor, front));
        assert!(held(&compositor, background));
        assert!(
            held(&compositor, bar),
            "no client would answer a redraw for the session's own bar"
        );
        assert_eq!(
            compositor.pending_redraws(),
            alloc::vec![],
            "no visible window is asked to present"
        );
        assert_eq!(compositor.take_released_notices(), alloc::vec![]);
        PRESSURE.report(PressureBand::Normal);
    }

    /// A window that has never presented holds no pixels, so memory pressure
    /// takes nothing from it and it is *not* told its content was released.
    ///
    /// That matters beyond the arithmetic: a release is what puts a window
    /// back to "awaiting its pixels", and an awaited window's next present
    /// deliberately does not map it. A contentless window reported as
    /// released would therefore stop being mappable and never appear at all,
    /// so the release path's own "released nothing, say nothing" rule is what
    /// keeps the first present in charge of showing it.
    #[test]
    fn an_unpresented_window_is_never_reported_released_and_still_maps() {
        static PRESSURE: ReportedPressure = ReportedPressure::unknown();
        PRESSURE.report(PressureBand::Normal);
        let (mut shell, mut compositor) = crate::tests::desktop_over(
            TaskbarConfig::bottom_bar(640, 480),
            mode(640, 480, DisplayFormat::Rgba8888),
            &PRESSURE,
        );
        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let m = mode(64, 48, DisplayFormat::Rgba8888);
        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_opened(window_owner(1), 7, &m, "view", WindowSizing::default())
                .expect("opens");
        }
        let wm = windows.wm_id(7).expect("recorded");

        PRESSURE.report(PressureBand::Critical);
        assert_eq!(
            shell.trim_caches(&mut compositor),
            0,
            "a window holding no pixels had some taken from it"
        );
        assert_eq!(
            compositor.take_released_notices(),
            alloc::vec![],
            "a window with nothing to release was told it had released"
        );
        PRESSURE.report(PressureBand::Normal);

        {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            host.window_presented(7, &m, &[0u8; 64 * 48 * 4], &whole(&m))
                .expect("presents");
        }
        assert!(
            compositor.window(wm).expect("live").is_visible(),
            "the first present no longer maps the window"
        );
    }

    #[test]
    fn minimising_on_an_already_tight_machine_releases_the_window_there_and_then() {
        // The band's wake is edge-triggered, so a desktop that acted only on
        // it never released a window the user minimised after pressure had
        // settled — the ordinary sequence, and the largest block the desktop
        // could have given back. The gesture is the other edge.
        static PRESSURE: ReportedPressure = ReportedPressure::unknown();
        PRESSURE.report(PressureBand::Normal);
        let (mut shell, mut compositor) = crate::tests::desktop_over(
            TaskbarConfig::bottom_bar(640, 480),
            mode(640, 480, DisplayFormat::Rgba8888),
            &PRESSURE,
        );
        shell.present(&mut compositor);

        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let window = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_sized(&mut host, 1, WindowSizing::default())
        };
        let held = |c: &Compositor, id| c.window(id).expect("window").has_content();
        assert!(held(&compositor, window));

        // The band moves to mild, and the desktop's answer to that wake keeps
        // the visible window's pixels — correctly, since it is on screen.
        PRESSURE.report(PressureBand::Mild);
        let _ = shell.trim_caches(&mut compositor);
        assert!(held(&compositor, window));
        let _ = compositor.pending_redraws();
        let _ = compositor.take_released_notices();

        // Now the user minimises it. No band change follows, and none is
        // needed: the pixels go, and the client is owed the news.
        assert!(shell.minimize_window(&mut compositor, window));
        assert!(!held(&compositor, window));
        assert_eq!(compositor.take_released_notices(), alloc::vec![window]);
        assert!(
            compositor.pending_redraws().is_empty(),
            "nothing is asked of an app whose window nobody can see"
        );

        // Raising it is what asks — the window picker's own path.
        assert!(shell.raise_window(&mut compositor, window));
        assert_eq!(compositor.pending_redraws(), alloc::vec![window]);
        PRESSURE.report(PressureBand::Normal);
    }

    #[test]
    fn minimising_a_comfortable_machines_window_keeps_its_pixels() {
        // Every release costs the owning app a repaint, so a machine with
        // memory to spare spends none: a minimise at normal pressure is a
        // visibility change and nothing else.
        static PRESSURE: ReportedPressure = ReportedPressure::unknown();
        PRESSURE.report(PressureBand::Normal);
        let (mut shell, mut compositor) = crate::tests::desktop_over(
            TaskbarConfig::bottom_bar(640, 480),
            mode(640, 480, DisplayFormat::Rgba8888),
            &PRESSURE,
        );
        shell.present(&mut compositor);

        let mut windows = SessionWindows::new();
        let mut picker = RecordingSlot::default();
        let window = {
            let mut absent = Absent::new();
            let mut host = absent.host(&mut shell, &mut compositor, &mut windows, &mut picker);
            open_one_sized(&mut host, 1, WindowSizing::default())
        };

        assert!(shell.minimize_window(&mut compositor, window));
        assert!(compositor.window(window).expect("window").has_content());
        assert!(compositor.take_released_notices().is_empty());
        assert!(compositor.pending_redraws().is_empty());
    }

    /// A menu restated because its application re-declared keeps the picture
    /// of its information sheet: the regression opened the sheet with the
    /// built-in glyph once the rows were restated.
    #[test]
    fn a_bar_menu_restated_by_a_re_declaration_keeps_its_sheets_picture() {
        use tairix_abi::window_ipc::{
            AppBarClick, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuRow, AppMenuSymbol,
        };
        use tairix_controls::RowIcon;

        use crate::menu::ChainPicture;

        let (mut shell, mut compositor, mut windows) = (
            crate::tests::shell(),
            crate::tests::compositor(),
            SessionWindows::new(),
        );
        with_owner((&mut shell, &mut compositor, &mut windows), false, |host| {
            let owner = window_owner(1);
            let declared = |label: &str| {
                let mut menu = AppMenu::EMPTY;
                menu.push(AppMenuRow::Info).expect("fits");
                let id = AppMenuItemId::new(1).expect("non-zero");
                let item = AppMenuItem::new(
                    id,
                    AppMenuLabel::new(label).expect("short"),
                    AppMenuSymbol::Open,
                );
                menu.push(AppMenuRow::Item(item.repeatable()))
                    .expect("fits");
                menu
            };
            let identity = host.apps.attested_identity(owner).expect("attested");
            let mut model = app_menu(&identity.name, &declared("Wrap"), &identity);
            host.apps.source_sheet(owner, &mut model);
            let subject = |revision| ChainOwner::Bar(MenuSubject::App { owner, revision });
            let geom = chain_geometry(host.shell.session(), host.compositor);
            host.menu
                .open(
                    subject(0),
                    model,
                    window_menu_placement(Rect::new(100, 100, 0, 0)),
                    &geom,
                )
                .expect("the bar menu opens");

            let bar = AppBar {
                event_endpoint: 0,
                click: AppBarClick::Open,
                menu: declared("Unwrap"),
                revision: 1,
            };
            assert_eq!(host.app_bar_declared(owner, &bar), Ok(()));
            assert_eq!(host.menu.owner(), Some(&subject(1)), "restated, not closed");

            let geom = chain_geometry(host.shell.session(), host.compositor);
            let at = host
                .menu
                .row_rect(0, 0, &geom)
                .expect("the sheet's row")
                .center();
            host.menu
                .handle(&InputEvent::PointerMoved { to: at }, at, &geom, 0);
            let source = RowIcon::Bundle(String::from("/System/Applications/TextEdit.app"));
            assert!(
                host.menu
                    .icon_wants(&geom)
                    .iter()
                    .any(|want| want.target == ChainPicture::Info && want.source == source),
                "the sheet asks for its bundle's picture"
            );
        });
    }
}
