//! One session in the front end: its worker driven through the session's
//! host, its status window while that is open, each context's screen window,
//! and its launches, followed as `tairix_riscos_app::launches` says.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{
    AppMenu, AppMenuItemId, MenuAnchor, MenuChild, MenuOwner, PointerAction, SlotPress,
    WindowEvent, WindowRegion, APP_MENU_LABEL_MAX,
};
use tairix_abi::Errno;
use tairix_collections::OrderedMap;
use tairix_crt::screen::Scaling;
use tairix_geometry::{Region, Scale};
use tairix_machines::window::Refusal;
use tairix_reclaim::PressureBand;
use tairix_riscos_app::bar::Command as ScreenCommand;
use tairix_riscos_app::carried::{self, Carried};
use tairix_riscos_app::guestbar::{self, GuestBar};
use tairix_riscos_app::guestmenu::{
    Anchoring, Clicked, Desk, GuestMenu, Refused as MenuRefused, Unfollowed,
};
use tairix_riscos_app::input::{self, wimp_code, ButtonOrder, ESCAPE};
use tairix_riscos_app::kept::SessionId;
use tairix_riscos_app::launches::{task_line, Again, Asks, Launches, BOOT_LINE};
use tairix_riscos_app::memory::Plan;
use tairix_riscos_app::panes::{self, Held, Step, To, Was};
use tairix_riscos_app::screen::{admits, footprint, unshown};
use tairix_riscos_app::stacking::{self, Follow, Placed};
use tairix_riscos_app::tasks::{shown, Command, Kind, Task, Tasks};
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_kernel::desktop::drag::DragView;
use tairix_riscos_kernel::desktop::wimp::handle::NONE;
use tairix_riscos_kernel::desktop::{DesktopFont, DesktopScreen};
use tairix_riscos_kernel::input::InputEvent as GuestInput;
use tairix_riscos_kernel::memory::Shared;
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_session::front::Why;
use tairix_riscos_session::host::Host;
use tairix_riscos_session::protocol::{
    Context, Cursor, Ending, Event, Screen, WindowShown, DESKTOP,
};
use tairix_rt::LogSink;
use tairix_sandbox::rt::{RtSessionChannel, SessionMembers};
use tairix_theme::Theme;
use tairix_window::app;
use tairix_window::{pointer_input_events, pointer_point, Desktop, Refused};

use crate::debugging::{self, DebugWindow};
use crate::files::{Delivered, Running};
use crate::front::Client;
use crate::screen::{Asked, ScreenWindow};
use crate::speaker;
use crate::status::StatusWindow;
use crate::wimp::{Opened, Shown, WimpWindow};
use tairix_audio::live::{Closings, Playback, Unheard};
use tairix_riscos_app::launch::Line;
use tairix_riscos_app::pacing::Pacing;
use tairix_riscos_app::APP_NAME;

/// A session's host.
pub type SessionHost = Host<RtSessionChannel, LogSink>;

/// Where a session's worker stands.
enum Stage {
    /// Its worker is being started.
    Starting,
    /// It runs.
    Running(Box<SessionHost>),
    /// It ended.
    Ended {
        /// For a reason its window tells.
        told: bool,
    },
}

/// The session's side of following its launches: its host asked, its status
/// told, whether what that shows changed, and whether the user is to be told.
struct Following<'a> {
    host: &'a mut SessionHost,
    tasks: &'a mut Tasks,
    shown: bool,
    telling: bool,
}

impl Asks for Following<'_> {
    fn launch(&mut self, line: &Line) -> Option<u32> {
        self.host
            .launch(&line.text, line.chosen, line.boots.is_some())
    }

    fn note(&mut self, note: String) {
        self.tasks.note(note);
        self.shown = true;
        self.telling = true;
    }

    fn boot_ended(&mut self) {
        self.tasks.boot_ended();
        self.shown = true;
    }
}

/// What a session needs of the front end as it is driven.
pub struct Around<'a> {
    /// The window client.
    pub client: &'a mut Client,
    /// The windows' event endpoint.
    pub endpoint: u64,
    /// The desktop.
    pub desktop: &'a Desktop,
    /// The theme windows are drawn in.
    pub theme: &'a Theme,
    /// The clock.
    pub now: u64,
    /// How new screens are scaled.
    pub scaling: Scaling,
    /// Which button is which.
    pub order: ButtonOrder,
}

impl<'a> Around<'a> {
    fn looks(&self) -> (Scale, &'a Theme) {
        (self.desktop.scale(), self.theme)
    }
}

/// What a session asks of the front end.
pub enum Need {
    /// A relay carried, its reply to come back.
    Relay {
        /// To whom.
        side: Side,
        /// Its serial.
        serial: u32,
        /// The context it is made for.
        context: Context,
        /// The request.
        request: Vec<u8>,
    },
    /// A command from its window.
    Command(Command),
    /// A program handed over, which stopped reaching for chips only machine
    /// mode models, to be run again there.
    MachineMode {
        /// What it ran, kept, and how it goes there.
        again: Again<Running>,
        /// Why it stopped.
        why: String,
    },
}

/// What an event the worker sent says, held past the host's lending of it.
enum Telling {
    Launched {
        serial: u32,
        context: Context,
    },
    Started {
        context: Context,
        line: Vec<u8>,
    },
    Refused {
        serial: u32,
        error: Option<String>,
    },
    Screen {
        context: Context,
        screen: Screen,
    },
    Cursor {
        context: Context,
        cursor: Option<Cursor>,
    },
    PointerAt {
        context: Context,
        at: (i32, i32),
    },
    PointerSet {
        context: Context,
    },
    Hourglass {
        context: Context,
        shown: bool,
    },
    Own {
        context: Context,
        slot: u32,
        screen: u32,
    },
    Shared(Shared),
    Relay {
        side: Side,
        serial: u32,
        context: Context,
        request: Vec<u8>,
    },
    BootFailed {
        line: String,
        error: String,
    },
    BootOmitted {
        count: u32,
    },
    Ended {
        context: Context,
        ending: Option<String>,
        /// It stopped reaching for chips only machine mode models, and could
        /// run there.
        movable: bool,
    },
    Window {
        window: u32,
        context: Context,
        shown: Shown,
    },
    WindowGone {
        window: u32,
    },
    BarIcon {
        context: Context,
        icon: u32,
        label: String,
        size: [u32; 2],
        pixels: Vec<u8>,
    },
    BarIconGone {
        icon: u32,
    },
    BarOrder(Vec<u32>),
    Task {
        context: Context,
        name: Option<String>,
    },
    Unshown {
        context: Context,
    },
    Titled {
        context: Context,
        title: String,
    },
    Nothing,
}

/// What an ending says, where it is worth saying: none for a program that
/// exited cleanly or was quit.
fn ending_said(ending: &Ending<'_>) -> Option<String> {
    match ending {
        Ending::Exit { code: 0 } | Ending::Quit => None,
        Ending::Exit { code } => Some(format!("it exited with {code}")),
        Ending::Error(error) => Some(format!("{} (&{:X})", shown(error.text), error.number)),
        Ending::Fault => Some(String::from("it faulted")),
        Ending::Reset { .. } => Some(String::from("it reset the machine")),
        Ending::Unmodelled(Unmodelled::System { .. }) => Some(String::from(
            "it drove hardware TAIRiX Bridge does not model",
        )),
        Ending::Unmodelled(Unmodelled::Access { address, write }) => Some(format!(
            "it {} &{address:X}, which TAIRiX Bridge does not model",
            if *write { "wrote" } else { "read" }
        )),
        Ending::Boundary { refusal, .. } => Some(format!("{refusal}")),
    }
}

/// Whether `ending` is a 26-bit program's stop reaching for the chips
/// outside machine mode, which machine mode could run.
fn machine_mode_could(ending: &Ending<'_>) -> bool {
    matches!(ending, Ending::Boundary { refusal, bits26: true } if refusal.why.answered_in_machine_mode())
}

impl Telling {
    /// What `event` says; none where there was no memory to keep it.
    fn of(event: &Event<'_>) -> Option<Self> {
        Some(match *event {
            Event::Launched { serial, context } => Self::Launched { serial, context },
            Event::Started { context, line } => Self::Started {
                context,
                line: tairix_util::fallible::copied(line)?,
            },
            Event::Refused { serial, error } => Self::Refused {
                serial,
                error: error.map(|error| shown(error.text)),
            },
            Event::Screen { context, screen } => Self::Screen { context, screen },
            Event::Window {
                context,
                window,
                ref shown,
            } => Self::Window {
                window,
                context,
                shown: Shown::of(shown)?,
            },
            Event::BarIcon { .. } | Event::BarIconGone { .. } | Event::BarOrder(_) => {
                Self::of_bar(event)?
            }
            Event::WindowGone { window } => Self::WindowGone { window },
            Event::Task { context, name } => Self::Task {
                context,
                name: name.map(shown),
            },
            Event::Cursor { context, cursor } => Self::Cursor { context, cursor },
            Event::PointerAt { context, x, y } => Self::PointerAt {
                context,
                at: (x, y),
            },
            Event::PointerSet { context } => Self::PointerSet { context },
            Event::Hourglass { context, shown } => Self::Hourglass { context, shown },
            Event::Unshown { context } => Self::Unshown { context },
            Event::Titled { context, title } => Self::Titled {
                context,
                title: shown(title),
            },
            Event::Own {
                context,
                slot,
                screen,
            } => Self::Own {
                context,
                slot,
                screen,
            },
            Event::Shared(shared) => Self::Shared(shared),
            Event::Relay {
                serial,
                side,
                context,
                request,
                ..
            } => Self::Relay {
                side,
                serial,
                context,
                request: tairix_util::fallible::copied(request)?,
            },
            Event::BootFailed { line, error, .. } => Self::BootFailed {
                line: shown(line),
                error: shown(error.text),
            },
            Event::BootOmitted { count, .. } => Self::BootOmitted { count },
            Event::Ended { context, ending } => {
                if let Ending::Boundary { refusal, .. } = ending {
                    tairix_log::info(
                        &LogSink,
                        tairix_riscos_app::events::MACHINE_BOUNDARY,
                        &format!("TAIRiX Bridge: a program stopped: {refusal}"),
                    );
                }
                Self::Ended {
                    context,
                    ending: ending_said(&ending),
                    movable: machine_mode_could(&ending),
                }
            }
            Event::Credit { .. }
            | Event::Damage { .. }
            | Event::WindowDamage { .. }
            | Event::Pointer { .. }
            | Event::Sound { .. }
            | Event::Silent
            | Event::Menu { .. }
            | Event::MenuGone
            | Event::Drag(_)
            | Event::DragGone
            | Event::Debug(_) => Self::Nothing,
        })
    }
}

impl Telling {
    /// What an icon-bar event says; none where there was no memory to keep
    /// it.
    fn of_bar(event: &Event<'_>) -> Option<Self> {
        Some(match *event {
            Event::BarIcon {
                context,
                icon,
                ref shown,
            } => Self::BarIcon {
                context,
                icon,
                label: tairix_riscos_app::tasks::shown(shown.label),
                size: shown.size,
                pixels: tairix_util::fallible::copied(shown.pixels)?,
            },
            Event::BarIconGone { icon } => Self::BarIconGone { icon },
            Event::BarOrder(order) => {
                let mut icons = Vec::new();
                icons.try_reserve_exact(order.len()).ok()?;
                icons.extend(order.icons());
                Self::BarOrder(icons)
            }
            _ => Self::Nothing,
        })
    }
}

/// A session's guest icon-bar icons as slots on the desktop's bar, and its
/// own windows shown under the slots of their tasks' icons.
struct GuestSlots {
    bar: GuestBar,
    /// The context each Wimp window's task runs in, by handle.
    contexts: OrderedMap<u32, Context>,
    /// The slot each of its own windows was last shown under, by handle.
    shown: OrderedMap<u32, u64>,
    /// Its windows are owed showing again under their tasks' slots.
    owed: bool,
    /// The slots being presented at a paint, kept for the next.
    sending: Vec<u64>,
    /// A slot was withdrawn, so room may have come on the desktop's bar.
    freed: bool,
    /// The user was told the desktop's bar holds no more of its icons.
    said_full: bool,
}

impl GuestSlots {
    const fn new(session: SessionId) -> Self {
        Self {
            bar: GuestBar::new(session),
            contexts: OrderedMap::new(),
            shown: OrderedMap::new(),
            owed: false,
            sending: Vec::new(),
            freed: false,
            said_full: false,
        }
    }

    /// Wimp window `window` of `context`'s task shown: whether it was noted.
    /// A window shown again for its task as it was changes nothing here.
    fn window(&mut self, window: u32, context: Context) -> bool {
        if self.contexts.get(&window) == Some(&context) {
            return true;
        }
        self.owed = true;
        self.contexts.try_insert(window, context).is_ok()
    }

    fn window_gone(&mut self, window: u32) {
        self.contexts.remove(&window);
        self.shown.remove(&window);
    }

    /// Guest icon `icon` of `context`'s task drawn: its slot presented again
    /// at the next paint, where it has its place.
    fn drawn(
        &mut self,
        (context, icon): (Context, u32),
        label: String,
        size: [u32; 2],
        pixels: Vec<u8>,
    ) -> Result<(), Errno> {
        self.bar.drawn((context, icon), label, size, pixels)
    }

    fn gone(&mut self, client: &mut Client, icon: u32) {
        if let Some(slot) = self.bar.gone(icon) {
            self.owed = true;
            self.freed = true;
            if let Err(err) = client.remove_hosted_slot(slot) {
                app::report(
                    APP_NAME,
                    format!("a RISC OS icon's slot stayed on the bar ({err})"),
                );
            }
        }
    }

    fn ordered(&mut self, order: Vec<u32>) {
        self.bar.ordered(order.into_iter());
        self.owed = true;
    }

    /// Slot `slot` presented on the desktop's bar as it now stands.
    fn present(&self, (client, endpoint): (&mut Client, u64), slot: u64) {
        let Some((declared, pixels)) = self.bar.declaration(slot, endpoint) else {
            return;
        };
        if let Err(err) = client.set_hosted_slot(declared, pixels) {
            app::report(
                APP_NAME,
                format!("a RISC OS icon could not be put on the bar ({err})"),
            );
        }
    }

    /// Each slot owed presenting presented once, then each of `windows` of
    /// its own shown under the slot its task's icons give it now, the
    /// session's own slot for a task with none.
    fn follow(
        &mut self,
        (client, endpoint): (&mut Client, u64),
        windows: &OrderedMap<u32, WimpWindow>,
    ) {
        let mut sending = core::mem::take(&mut self.sending);
        self.bar.take_unsent(&mut sending);
        for slot in sending.drain(..) {
            self.present((&mut *client, endpoint), slot);
        }
        self.sending = sending;
        if !core::mem::take(&mut self.owed) {
            return;
        }
        // A task's slot, found once however many of its windows there are.
        let mut found: OrderedMap<Context, u64> = OrderedMap::new();
        for (&handle, window) in windows {
            if window.opened() != Opened::Own {
                continue;
            }
            let Some(&context) = self.contexts.get(&handle) else {
                continue;
            };
            let slot = if let Some(&slot) = found.get(&context) {
                slot
            } else {
                let slot = self.bar.slot_for(context).unwrap_or(0);
                // Unnoted for want of memory, it is only found again.
                let _ = found.try_insert(context, slot);
                slot
            };
            if self.shown.get(&handle).copied().unwrap_or(0) == slot {
                continue;
            }
            if self.shown.try_insert(handle, slot).is_err() {
                self.owed = true;
                continue;
            }
            if let Err(err) = client.set_window_slot(window.id(), slot) {
                app::report(
                    APP_NAME,
                    format!("a RISC OS window stayed under its slot ({err})"),
                );
            }
        }
    }

    /// Every slot withdrawn and forgotten: the desktop takes them with the
    /// application besides, should this go unsent.
    fn withdraw(&mut self, client: &mut Client) {
        for slot in self.bar.slots() {
            let _ = client.remove_hosted_slot(slot);
            self.freed = true;
        }
        self.bar.clear();
        self.contexts.clear();
        self.shown.clear();
        self.owed = false;
    }
}

/// A session's panes as they are settled: those newly opened, held until the
/// windows they stand in front of are known and opened at the next paint, and
/// whether a window was told or went since they were last settled.
struct Panes {
    unplaced: OrderedMap<u32, Shown>,
    owed: bool,
}

/// One session.
pub struct Session {
    id: SessionId,
    kind: Kind,
    /// Which machine the user knows it as.
    number: u32,
    tasks: Tasks,
    /// Its status window, while it is open.
    window: Option<StatusWindow>,
    /// It has something to tell the user, whose window may be closed.
    telling: bool,
    /// How the list of machines names it may have changed.
    relisted: bool,
    stage: Stage,
    members: SessionMembers,
    screens: OrderedMap<Context, ScreenWindow>,
    /// The Wimp's windows shown, by their handles.
    windows: OrderedMap<u32, WimpWindow>,
    /// The desktop its Wimp sees.
    screen: DesktopScreen,
    /// The keys held at them, as its desktop was told.
    desktop_keys: input::Held,
    /// Its panes as they are settled.
    panes: Panes,
    /// When a held step of a nested window's bars repeats next.
    repeat_due: Option<u64>,
    /// What it runs, followed from the asking to each task's end, each
    /// launch's copy of what it runs kept to run it again in machine mode.
    launches: Launches<Running>,
    /// The screen windows of contexts reset, by the serial of the launch
    /// whose context takes each over.
    parked: OrderedMap<u32, ScreenWindow>,
    /// It ended since the front end last asked.
    just_ended: bool,
    /// The most its screens may hold of the front end, from its plan.
    screens_most: u64,
    /// The contexts whose screens were too large to show, said once each.
    unshown: Vec<Context>,
    /// The Wimp windows refused for want of room, each noted once until it
    /// goes.
    refused: Vec<u32>,
    /// The titles of their own that contexts' command windows have.
    titles: OrderedMap<Context, String>,
    /// Its speaker's stream, once it is had.
    speaker: Option<Playback>,
    /// How its run's sound is paced.
    pacing: Pacing,
    /// The streams let go, for the audio worker to close off the window loop.
    closing: Closings,
    /// Its debugger's window, while open.
    debugging: Option<DebugWindow>,
    /// The record of its start, logged once its worker is first heard from:
    /// a worker that ends at its beginning started nothing.
    unheard: Option<String>,
    /// Its guest's icon-bar icons as slots on the desktop's bar.
    slots: GuestSlots,
    /// Its guest's menu as the desktop's menu chain.
    menu: GuestMenu,
    /// The drag its guest began, as the desktop carries it.
    drag: Option<Carried>,
}

/// The desktop a session's guest menu is followed through: the window
/// client, and the session's slots and windows it hangs from.
struct MenuDesk<'a> {
    client: &'a mut Client,
    slots: &'a GuestSlots,
    windows: &'a OrderedMap<u32, WimpWindow>,
}

/// Where in shown Wimp window `window` the guest's point `at` lies, in its
/// client pixels, as a chain's anchor.
fn anchored_in(window: &WimpWindow, at: [i32; 2]) -> Option<MenuAnchor> {
    let ([x0, _, _, y1], unit) = window.visible();
    let unit = unit.max(1);
    let region = WindowRegion::new(
        at[0].saturating_sub(x0) / unit,
        y1.saturating_sub(at[1]) / unit,
        0,
        0,
    )
    .ok()?;
    Some(MenuAnchor::Window {
        window_id: window.id(),
        region,
    })
}

impl MenuDesk<'_> {
    /// Where `anchoring` hangs a chain: from the icon or window clicked, or
    /// else from its task's window under the tree's top left or its task's
    /// icon on the bar.
    fn anchor(&self, anchoring: Anchoring) -> Option<MenuAnchor> {
        let clicked = match anchoring.clicked {
            Clicked::Bar(icon) => self
                .slots
                .bar
                .slot(icon)
                .map(|slot_id| MenuAnchor::Slot { slot_id }),
            Clicked::Window(window) => self
                .windows
                .get(&window)
                .and_then(|shown| anchored_in(shown, anchoring.at)),
            Clicked::Nothing => None,
        };
        clicked.or_else(|| {
            let under = self.windows.iter().find(|&(handle, shown)| {
                let ([x0, y0, x1, y1], _) = shown.visible();
                let [x, y] = anchoring.at;
                self.slots.contexts.get(handle) == Some(&anchoring.context)
                    && (x0..x1).contains(&x)
                    && (y0..y1).contains(&y)
            });
            under
                .and_then(|(_, shown)| anchored_in(shown, anchoring.at))
                .or_else(|| {
                    let slot_id = self.slots.bar.slot_for(anchoring.context)?;
                    Some(MenuAnchor::Slot { slot_id })
                })
        })
    }
}

impl Desk for MenuDesk<'_> {
    fn open(&mut self, anchoring: Anchoring, menu: &AppMenu) -> Result<(MenuOwner, u64), Errno> {
        let anchor = self.anchor(anchoring).ok_or(Errno::NotFound)?;
        let open_id = self.client.open_menu(anchor, menu)?;
        Ok((anchor.owner(), open_id))
    }

    fn restate(
        &mut self,
        owner: MenuOwner,
        open_id: u64,
        revision: u32,
        menu: &AppMenu,
    ) -> Result<(), Errno> {
        self.client.restate_menu(owner, open_id, revision, menu)
    }

    fn give(
        &mut self,
        owner: MenuOwner,
        at: (u64, AppMenuItemId),
        child: &MenuChild,
    ) -> Result<(), Errno> {
        self.client.give_menu_child(owner, at, child)
    }

    fn end(&mut self, owner: MenuOwner, open_id: u64) -> Result<(), Errno> {
        self.client.end_menu(owner, open_id)
    }

    fn ask_text(&mut self, owner: MenuOwner, open_id: u64) -> Result<(), Errno> {
        self.client.ask_menu_text(owner, open_id)
    }

    fn window_of(&self, window: u32) -> Option<u64> {
        self.windows.get(&window).map(WimpWindow::id)
    }
}

/// What `event` tells of the guest's `menu` or `drag`, which the desktop
/// shows above every window: what the user is told of one that is lost.
fn seat_told(
    event: &Event<'_>,
    (menu, drag): (&mut GuestMenu, &mut Option<Carried>),
    windows: &OrderedMap<u32, WimpWindow>,
    client: &mut Client,
) -> Option<&'static str> {
    match *event {
        Event::Menu { context, shown } => {
            if menu.told(context, shown).is_err() {
                return Some(
                    "A RISC OS menu could not be shown: there was no memory to follow it.",
                );
            }
        }
        Event::MenuGone => menu.gone(),
        Event::Drag(ref view) => *drag = carry(client, windows, view),
        Event::DragGone => {
            let begun_in = drag.take().and_then(|drag| windows.get(&drag.window()));
            if let Some(window) = begun_in {
                let _ = client.drop_hosted_drag(window.id());
            }
        }
        _ => {}
    }
    None
}

/// The desktop asked to carry drag `view` from the one of `windows` it began
/// in: none where that does not show or could not be asked, its guest then
/// given the pointer over that window alone.
fn carry(
    client: &mut Client,
    windows: &OrderedMap<u32, WimpWindow>,
    view: &DragView<'_>,
) -> Option<Carried> {
    let window = windows.get(&view.window)?;
    let (carried, drag, pixels) = Carried::of(view, window.id())?;
    client.carry_hosted_drag(drag, pixels).ok()?;
    Some(carried)
}

/// The host of a session running.
fn running(stage: &mut Stage) -> Option<&mut SessionHost> {
    match stage {
        Stage::Running(host) => Some(&mut **host),
        Stage::Starting | Stage::Ended { .. } => None,
    }
}

impl Session {
    /// Session `id` of `kind`, machine `number` to the user, its worker yet to
    /// start and no window open, its Wimp to see `screen`, offering a run in
    /// the shared session where `offers_shared`.
    pub fn new(
        id: SessionId,
        (kind, number): (Kind, u32),
        offers_shared: bool,
        screen: DesktopScreen,
        members: SessionMembers,
    ) -> Self {
        Self {
            id,
            kind,
            number,
            tasks: Tasks::new((kind, number), 0, offers_shared),
            window: None,
            telling: false,
            relisted: true,
            stage: Stage::Starting,
            members,
            screens: OrderedMap::new(),
            windows: OrderedMap::new(),
            screen,
            desktop_keys: input::Held::default(),
            panes: Panes {
                unplaced: OrderedMap::new(),
                owed: false,
            },
            repeat_due: None,
            launches: Launches::new(kind.isolated()),
            parked: OrderedMap::new(),
            just_ended: false,
            screens_most: 0,
            unshown: Vec::new(),
            refused: Vec::new(),
            titles: OrderedMap::new(),
            speaker: None,
            pacing: Pacing::new(),
            closing: Closings::default(),
            debugging: None,
            unheard: None,
            slots: GuestSlots::new(id),
            menu: GuestMenu::default(),
            drag: None,
        }
    }

    /// Its status window opened, where it is not.
    ///
    /// # Errors
    ///
    /// Why it could not be.
    pub fn open_window(&mut self, around: &mut Around<'_>) -> Result<(), String> {
        if self.window.is_none() {
            self.window = Some(StatusWindow::open(around, &self.tasks)?);
        }
        self.telling = false;
        Ok(())
    }

    /// Its status window closed, the session going on without one.
    pub fn close_window(&mut self, client: &mut Client) {
        if let Some(window) = self.window.take() {
            window.close(client);
        }
    }

    /// The user read what its window said, and closed it.
    pub fn read(&mut self) {
        self.launches.read();
    }

    /// The desktop refused to make its status window: let go.
    pub fn window_refused(&mut self) {
        self.window = None;
    }

    /// Whether it has something to tell the user that no window of its in
    /// their sight tells: once for each time it had.
    pub fn take_telling(&mut self) -> bool {
        core::mem::take(&mut self.telling)
            && !self.window.as_ref().is_some_and(StatusWindow::on_show)
    }

    /// Whether how the list of machines names it may have changed since last
    /// asked.
    pub fn take_relisted(&mut self) -> bool {
        core::mem::take(&mut self.relisted)
    }

    /// How a list of machines names it.
    pub fn listed_as(&self) -> String {
        self.tasks.listed_as(APP_MENU_LABEL_MAX)
    }

    /// Whether nothing is lost by its ending: it ended, or nothing runs in it
    /// or waits to.
    pub fn spent(&self) -> bool {
        match self.stage {
            Stage::Starting => false,
            Stage::Running(_) => self.launches.idle(),
            Stage::Ended { .. } => true,
        }
    }

    /// Its window, where open, to be painted whole.
    fn owe(&mut self) {
        if let Some(window) = &mut self.window {
            window.owe();
        }
    }

    /// Its speaker's stream adopted, any it had let go, and the worker told;
    /// one for a session no longer running is let go.
    pub fn sounding(&mut self, playback: Playback) {
        if !self.running() {
            self.close_later(playback);
            return;
        }
        self.let_speaker_go();
        self.speaker = Some(playback);
        self.tell_speaker();
    }

    /// The streams it let go, for the audio worker to close.
    pub const fn closings(&mut self) -> &mut Closings {
        &mut self.closing
    }

    /// `playback` let go, held for the audio worker to close.
    fn close_later(&mut self, playback: Playback) {
        self.closing
            .let_go(playback, |why| app::report(APP_NAME, why));
    }

    /// Its speaker's notices came: what waits played, and the worker told how
    /// it stands.
    pub fn speaker_woke(&mut self) {
        let woke = self.speaker.as_mut().map(Playback::woke);
        if let Some(Err(why)) = woke {
            self.speaker_failed(why);
        } else {
            self.tell_speaker();
        }
    }

    /// The worker told how the speaker stands, where that is news.
    fn tell_speaker(&mut self) {
        if let (Stage::Running(host), Some(playback)) = (&mut self.stage, &mut self.speaker) {
            if let Some(standing) = self.pacing.news(speaker::standing(playback)) {
                host.speaker(Some(standing));
            }
        }
    }

    /// Its speaker's notices watched while they may be news to the worker:
    /// the session running and not stopped in its debugger, and its pacing
    /// not resting them.
    pub fn follow_speaker(&mut self) {
        let stopped = matches!(&self.stage, Stage::Running(host) if host.debug_stopped());
        let listening = self.running() && !stopped && !self.pacing.rests();
        let Some(playback) = self.speaker.as_mut() else {
            return;
        };
        if let Err(why) = playback.set_listening(listening, |why| app::report(APP_NAME, why)) {
            self.speaker_failed(why);
        }
    }

    /// The speaker's stream to be let go, `why`: closed, the worker told there
    /// is none, and said.
    fn speaker_failed(&mut self, why: Unheard) {
        self.let_speaker_go();
        if let Stage::Running(host) = &mut self.stage {
            host.speaker(None);
        }
        self.aside(format!("The session went silent: {why}."));
    }

    fn let_speaker_go(&mut self) {
        self.pacing.let_go();
        if let Some(playback) = self.speaker.take() {
            self.close_later(playback);
        }
    }

    /// Whether it ended since last asked: once, as its worker was let go.
    pub const fn take_ended(&mut self) -> bool {
        core::mem::replace(&mut self.just_ended, false)
    }

    /// Which session it is.
    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Its kind.
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Which machine the user knows it as.
    pub const fn number(&self) -> u32 {
        self.number
    }

    /// Its status window's id, while it is open.
    pub fn window_id(&self) -> Option<u64> {
        self.window.as_ref().map(StatusWindow::id)
    }

    /// Whether `window` is one of its windows.
    pub fn owns(&self, window: u64) -> bool {
        self.window_id() == Some(window)
            || self.screen_of(window).is_some()
            || self.windows.values().any(|shown| shown.id() == window)
    }

    /// The context whose screen `window` is.
    fn screen_of(&self, window: u64) -> Option<Context> {
        self.screens
            .iter()
            .find(|(_, screen)| screen.id() == window)
            .map(|(&context, _)| context)
    }

    /// Whether it ended of itself with nothing to tell.
    pub const fn finished(&self) -> bool {
        matches!(self.stage, Stage::Ended { told: false })
    }

    /// Whether its worker runs.
    pub const fn running(&self) -> bool {
        matches!(self.stage, Stage::Running(_))
    }

    /// `note`, of something the user asked for that was not done or of an end
    /// they did not ask for, told them: its window comes up to say it.
    pub fn note(&mut self, note: String) {
        self.aside(note);
        self.telling = true;
    }

    /// `note`, of something wanting that stops nothing the user asked for, kept
    /// for when they look: its window says it, and does not come up to.
    pub fn aside(&mut self, note: String) {
        self.tasks.note(note);
        self.owe();
    }

    /// Whether a file may be run in the shared session from its window.
    pub fn offer_shared(&mut self, offers: bool) {
        self.tasks.offer_shared(offers);
        self.owe();
    }

    /// Its worker started as `host` with `plan`'s memory; `delivered`
    /// launched once its boot has ended, at once in machine mode, which
    /// boots nothing.
    pub fn started(
        &mut self,
        mut host: Box<SessionHost>,
        plan: &Plan,
        delivered: Option<Delivered>,
    ) {
        self.tasks.ram(plan.guest.bytes());
        self.screens_most = plan.screens_bytes;
        let kind = match self.kind {
            Kind::Shared => "the shared",
            Kind::Isolated => "an isolated",
            Kind::Machine(_) => "a machine mode",
        };
        self.unheard = Some(format!(
            "TAIRiX Bridge: {kind} session started, its guest {} MiB",
            plan.guest.bytes() >> 20
        ));
        host.run(true);
        self.pacing = Pacing::new();
        self.owe();
        if self.kind.machine().is_none() {
            let Some(serial) = host.boot() else {
                self.stage = Stage::Running(host);
                if let Some(kept) = delivered.and_then(|delivered| delivered.kept) {
                    self.launches.let_go(kept);
                }
                self.note(String::from("its boot could not be asked for"));
                self.end(true);
                return;
            };
            self.launches.booting(serial);
        }
        self.stage = Stage::Running(host);
        if let Some(delivered) = delivered {
            self.launch_delivered(delivered);
        }
    }

    /// `delivered`'s lines launched in order, each after the boot and every
    /// `!Boot` before it has ended, what it runs kept until its task ends;
    /// refused, and said, once the session has ended.
    pub fn launch_delivered(&mut self, delivered: Delivered) {
        let Delivered { lines, kept } = delivered;
        if !self.running() {
            if let Some(last) = lines.last() {
                self.note(format!(
                    "{} could not run: its session has ended.",
                    task_line(&last.text)
                ));
            }
            if let Some(kept) = kept {
                self.launches.let_go(kept);
            }
            return;
        }
        let ends = self.following(|launches, following| launches.queue(lines, kept, following));
        self.ends(ends.flatten());
    }

    /// `step` taken over its launches, its host asked and its window told,
    /// the window owed a repaint only where what it shows changed: what it
    /// came to, none where the session does not run.
    fn following<T>(
        &mut self,
        step: impl FnOnce(&mut Launches<Running>, &mut Following<'_>) -> T,
    ) -> Option<T> {
        let Stage::Running(host) = &mut self.stage else {
            return None;
        };
        let mut following = Following {
            host,
            tasks: &mut self.tasks,
            shown: false,
            telling: false,
        };
        let came = step(&mut self.launches, &mut following);
        let Following { shown, telling, .. } = following;
        self.telling |= telling;
        if shown {
            self.owe();
        }
        Some(came)
    }

    /// The session ended where following its launches says it does, an
    /// isolated one with nothing left to run: kept where it ended for a reason
    /// its window tells.
    fn ends(&mut self, ends: Option<bool>) {
        let Some(told) = ends else {
            return;
        };
        tairix_log::info(
            &LogSink,
            tairix_riscos_app::events::SESSION_ENDED,
            "TAIRiX Bridge: an isolated session ended with nothing left to run",
        );
        self.end(told);
    }

    /// Its worker could not be started, for `why`.
    pub fn refused(&mut self, why: &str) {
        self.note(format!("The session could not start: {why}."));
        self.stage = Stage::Ended { told: true };
    }

    /// The machine's memory pressure is now `band`.
    pub fn pressure(&mut self, band: PressureBand) {
        if let Stage::Running(host) = &mut self.stage {
            host.pressure(band);
        }
    }

    /// The desktop's text is now `font`.
    pub fn font(&mut self, font: DesktopFont) {
        if let Stage::Running(host) = &mut self.stage {
            host.font(font);
        }
    }

    /// The desktop its Wimp sees is now `screen`: each window's task asked to
    /// open it where on that it stands.
    pub fn desktop_screen(&mut self, client: &mut Client, screen: DesktopScreen) {
        let before = core::mem::replace(&mut self.screen, screen);
        let Stage::Running(host) = &mut self.stage else {
            return;
        };
        host.desktop_screen(screen);
        for window in self.windows.values_mut() {
            if let Some(asked) = window.rescreened(client, before, screen) {
                host.ask_window(asked);
            }
        }
    }

    /// `context`'s program showed the user something outside the session's own
    /// windows.
    pub fn showed(&mut self, context: Context) {
        self.launches.seen(context);
    }

    /// `context`'s program asked for a file to be changed.
    pub fn wrote(&mut self, context: Context) {
        self.launches.touched(context);
    }

    /// Relay `serial`'s reply, or none where it could not be carried.
    pub fn answer(&mut self, serial: u32, reply: Option<&[u8]>) {
        if let Stage::Running(host) = &mut self.stage {
            match reply {
                Some(reply) => host.answer(serial, reply),
                None => host.unanswered(serial),
            };
        }
    }

    /// Every screen scaled `scaling`.
    pub fn scale(&mut self, scaling: Scaling) {
        for screen in self.screens.values_mut() {
            screen.scale(scaling);
        }
    }

    /// The wait-set kept in step with what the session wants.
    pub fn sync(&mut self) {
        let (descriptors, read, write) = match &self.stage {
            Stage::Running(host) => (host.descriptors(), host.wants_read(), host.wants_write()),
            Stage::Starting | Stage::Ended { .. } => (None, false, false),
        };
        if self.members.sync(descriptors, read, write).is_err() {
            app::report(APP_NAME, "a session's pipes could not be watched");
        }
    }

    /// The session's pipes fired: `read` and `write` readiness.
    pub fn fired(&mut self, read: bool, write: bool) {
        if let Stage::Running(host) = &mut self.stage {
            if read {
                host.on_readable();
            }
            if write {
                host.on_writable();
            }
        }
    }

    /// Everything the worker sent taken; what the front end must do for it
    /// pushed onto `needs`.
    pub fn pump(&mut self, around: &mut Around<'_>, needs: &mut Vec<Need>) {
        let mut relaying = None;
        loop {
            let Stage::Running(host) = &mut self.stage else {
                return;
            };
            if let (Some(ask), Some(win)) = (relaying.take(), self.debugging.as_mut()) {
                debugging::relay(win, ask, Some(&mut **host));
            }
            let shown = host.debugging();
            let telling = match host.told() {
                Ok(None) => return,
                Ok(Some(told)) => {
                    if let Some(said) = self.unheard.take() {
                        tairix_log::info(
                            &LogSink,
                            tairix_riscos_app::events::SESSION_STARTED,
                            &said,
                        );
                    }
                    match told.event {
                        Event::Damage { context, first, .. } => {
                            if let Some(screen) = self.screens.get_mut(&context) {
                                screen.damage(first, told.pixels);
                            }
                            continue;
                        }
                        Event::WindowDamage { window, first, .. } => {
                            let looks = around.looks();
                            if self.panes.unplaced.contains_key(&window) {
                                // Every window a pass tells comes before any of
                                // their rows, so the pane can be placed now.
                                let Some(rows) = tairix_util::fallible::copied(told.pixels) else {
                                    continue;
                                };
                                self.settle_panes((&mut *around.client, around.endpoint), looks);
                                if let Some(shown) = self.windows.get_mut(&window) {
                                    shown.damage(first, &rows);
                                }
                            } else if let Some(shown) = self.windows.get_mut(&window) {
                                shown.damage(first, told.pixels);
                            }
                            continue;
                        }
                        Event::Pointer { context, shape } => {
                            if let Some(screen) = self.screens.get_mut(&context) {
                                screen.pointer(around.client, shape.as_ref());
                            }
                            continue;
                        }
                        Event::Sound { frames } => {
                            self.pacing.taken(frames.len());
                            let played =
                                self.speaker.as_mut().map(|playback| playback.play(frames));
                            if let Some(Err(why)) = played {
                                self.speaker_failed(why);
                            }
                            continue;
                        }
                        Event::Silent => {
                            self.pacing.fell_silent();
                            if let Some(playback) = self.speaker.as_mut() {
                                playback.rest();
                            }
                            self.tell_speaker();
                            continue;
                        }
                        ref event @ (Event::Menu { .. }
                        | Event::MenuGone
                        | Event::Drag(_)
                        | Event::DragGone) => {
                            let guest = (&mut self.menu, &mut self.drag);
                            let lost = seat_told(event, guest, &self.windows, around.client);
                            if let Some(why) = lost {
                                self.note(String::from(why));
                            }
                            continue;
                        }
                        Event::Debug(ref said) => {
                            relaying = self
                                .debugging
                                .as_mut()
                                .filter(|_| shown)
                                .and_then(|win| debugging::heard(win, said));
                            continue;
                        }
                        ref event => Telling::of(event),
                    }
                }
                Err(why) => {
                    self.ended_for(why);
                    return;
                }
            };
            match telling {
                Some(telling) => self.tell(telling, around, needs),
                None => self.note(String::from(
                    "An event was lost: there was no memory to keep it.",
                )),
            }
        }
    }

    fn tell(&mut self, telling: Telling, around: &mut Around<'_>, needs: &mut Vec<Need>) {
        match telling {
            Telling::Launched { serial, context } => self.launched(around.client, serial, context),
            Telling::Started { context, line } => self.guest_started(context, &line),
            Telling::Refused { serial, error } => self.refused_launch(around, serial, error),
            Telling::Screen { context, screen } => self.shown(around, context, screen),
            Telling::Cursor { context, cursor } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.cursor(cursor, around.now);
                }
            }
            Telling::PointerAt { context, at } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.pointer_at(at.0, at.1);
                }
            }
            Telling::PointerSet { context } => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.pointer_set();
                }
            }
            Telling::Hourglass { context, shown } => self.tasks.busy(context, shown),
            Telling::Own {
                context,
                slot,
                screen,
            } => self.tasks.own(context, slot, screen),
            Telling::Shared(shared) => self.tasks.shared(shared),
            Telling::Relay {
                side,
                serial,
                context,
                request,
            } => {
                if side == Side::Desktop {
                    self.launches.seen(context);
                }
                needs.push(Need::Relay {
                    side,
                    serial,
                    context,
                    request,
                });
            }
            Telling::BootFailed { line, error } => {
                self.tasks.boot_failed(&line, &error);
                self.owe();
            }
            Telling::BootOmitted { count } => self.tasks.boot_omitted(count),
            Telling::Ended {
                context,
                ending,
                movable,
            } => self.context_ended(around, context, ending, movable, needs),
            Telling::Window {
                window,
                context,
                shown,
            } => self.window_shown(around, (window, context), &shown),
            bar
            @ (Telling::BarIcon { .. } | Telling::BarIconGone { .. } | Telling::BarOrder(_)) => {
                self.told_bar(around, bar);
            }
            Telling::Task { context, name } => {
                if name.is_some() {
                    self.launches.touched(context);
                }
                self.tasks.named(context, name);
                self.relisted = true;
                self.owe();
            }
            Telling::Unshown { context } => {
                if let Some(window) = self.screens.remove(&context) {
                    window.close(around.client);
                }
            }
            Telling::Titled { context, title } => self.titled(around.client, context, title),
            Telling::WindowGone { window } => {
                self.slots.window_gone(window);
                self.panes.owed = true;
                self.panes.unplaced.remove(&window);
                self.refused.retain(|&other| other != window);
                if let Some(shown) = self.windows.remove(&window) {
                    if self.shows(&shown) {
                        shown.close(around.client);
                    }
                }
            }
            Telling::Nothing => {}
        }
    }

    /// A guest icon-bar icon drawn, gone, or the icons moved along the bar:
    /// their slots presented, withdrawn or presented again, an icon showing
    /// no text labelled with its task's name.
    fn told_bar(&mut self, around: &mut Around<'_>, told: Telling) {
        match told {
            Telling::BarIcon {
                context,
                icon,
                label,
                size,
                pixels,
            } => {
                let label = if label.is_empty() {
                    self.tasks
                        .name_of(context)
                        .map(String::from)
                        .unwrap_or_default()
                } else {
                    label
                };
                self.launches.seen(context);
                match self.slots.drawn((context, icon), label, size, pixels) {
                    Ok(()) => {}
                    Err(Errno::NoSpace) => self.bar_full(),
                    Err(_) => self.note(String::from(
                        "A RISC OS icon could not be put on the bar: there was no memory to note it.",
                    )),
                }
            }
            Telling::BarIconGone { icon } => self.slots.gone(around.client, icon),
            Telling::BarOrder(order) => self.slots.ordered(order),
            _ => {}
        }
    }

    /// A press on guest slot `slot_id`, made under its declaration of
    /// `revision`, given the guest's Wimp as a click on its icon, its button
    /// read in the user's `order`.
    pub fn slot_pressed(&mut self, slot_id: u64, press: (SlotPress, ButtonOrder), revision: u32) {
        let Some(click) = self.slots.bar.pressed(slot_id, press, revision) else {
            return;
        };
        if let Stage::Running(host) = &mut self.stage {
            host.input(DESKTOP, click);
        }
    }

    /// Launch `serial` was refused with `error`, none where the session had
    /// no room.
    fn refused_launch(&mut self, around: &mut Around<'_>, serial: u32, error: Option<String>) {
        if let Some(window) = self.parked.remove(&serial) {
            window.close(around.client);
        }
        let why = error.unwrap_or_else(|| String::from("the session had no room"));
        let ends = self.following(|launches, following| launches.refused(serial, &why, following));
        self.ends(ends.flatten());
    }

    fn launched(&mut self, client: &mut Client, serial: u32, context: Context) {
        if let Some(mut window) = self.parked.remove(&serial) {
            window.relaunched(client);
            self.keep_screen(client, context, window);
        }
        let line =
            self.following(|launches, following| launches.launched(serial, context, following));
        self.listed(context, line);
    }

    /// `context`, which the guest started itself, running `line`.
    fn guest_started(&mut self, context: Context, line: &[u8]) {
        let line = self.following(|launches, following| launches.started(context, line, following));
        self.listed(context, line);
    }

    /// `context` listed as a task running `line`, where the session runs.
    fn listed(&mut self, context: Context, line: Option<String>) {
        let Some(line) = line else {
            return;
        };
        self.tasks.launched(Task {
            context,
            line,
            slot: 0,
            screen: 0,
            paused: false,
            busy: false,
            name: None,
            asked_to_quit: false,
        });
        self.relisted = true;
        self.owe();
    }

    /// The title of `context`'s screen's window: its command window's own,
    /// or else its line.
    fn screen_title(&self, context: Context) -> String {
        self.titles.get(&context).cloned().unwrap_or_else(|| {
            self.launches
                .line(context)
                .map_or_else(|| String::from(BOOT_LINE), |line| task_line(&line.text))
        })
    }

    fn shown(&mut self, around: &mut Around<'_>, context: Context, screen: Screen) {
        self.launches.seen(context);
        let title = self.screen_title(context);
        let held = self.shown_bytes(Some(context), None);
        if !admits(self.screens_most, held, &screen) {
            if let Some(window) = self.screens.remove(&context) {
                window.close(around.client);
            }
            if !self.unshown.contains(&context) && self.unshown.try_reserve(1).is_ok() {
                self.unshown.push(context);
                self.note(format!(
                    "{title}'s screen is larger than its session may show."
                ));
            }
            return;
        }
        self.unshown.retain(|&other| other != context);
        if let Some(window) = self.screens.get_mut(&context) {
            window.screen(screen);
            return;
        }
        let looks = (around.endpoint, around.desktop, around.theme);
        match ScreenWindow::open(around.client, looks, screen, &title, around.scaling) {
            Ok(window) => self.keep_screen(around.client, context, window),
            Err(why) => self.note(unshown(&title, &why)),
        }
    }

    /// `context`'s command window titled `title`, or by its line again for
    /// an empty one: its screen's window retitled where it shows. A title
    /// there is no memory to keep leaves the line's.
    fn titled(&mut self, client: &mut Client, context: Context, title: String) {
        let own = !title.is_empty() && self.titles.try_reserve(1).is_ok();
        if own {
            let _ = self.titles.try_insert(context, title);
        } else {
            self.titles.remove(&context);
        }
        let title = self.screen_title(context);
        if let Some(window) = self.screens.get_mut(&context) {
            window.retitle(client, &title);
        }
    }

    /// Wimp window `window` shown as `shown` says:
    /// opened, or changed where it stands open; refused where it is larger
    /// than the session may show beside its screens and other windows.
    fn window_shown(
        &mut self,
        around: &mut Around<'_>,
        (window, context): (u32, Context),
        told: &Shown,
    ) {
        self.launches.seen(context);
        if !self.slots.window(window, context) {
            self.note(String::from(
                "A RISC OS window could not be shown under its application's slot: there was no memory to note it.",
            ));
        }
        let shown = told.as_shown();
        self.panes.owed = true;
        if self.windows.contains_key(&window) {
            if !self.has_room(Some(window), shown.pixels) {
                if let Some(open) = self.windows.remove(&window) {
                    open.close(around.client);
                }
                self.refuse(window);
            } else if let Some(open) = self.windows.get_mut(&window) {
                let asked = open.told(around.client, &shown, around.looks());
                if let (Some(asked), Stage::Running(host)) = (asked, &mut self.stage) {
                    host.ask_window(asked);
                }
            }
            return;
        }
        // A pane is placed from the window behind it, which this turn may yet
        // tell of, so it opens once the turn's windows are all known.
        if told.stood(window).carried() {
            let held = Shown::of(&shown).map(|held| self.panes.unplaced.try_insert(window, held));
            if !matches!(held, Some(Ok(_))) {
                self.note(String::from(
                    "A RISC OS window could not be shown: there was no memory to follow it.",
                ));
            }
            return;
        }
        let looks = around.looks();
        let opened = if told.is_backdrop() {
            Opened::on_desktop(told.visible(), self.screen)
        } else {
            Opened::Own
        };
        self.open_guest_window(
            (around.client, around.endpoint),
            (window, &shown),
            opened,
            looks,
        );
    }

    /// Wimp window `window` opened on the desktop as `opened` where the
    /// session may show it beside its screens and other windows.
    fn open_guest_window(
        &mut self,
        (client, endpoint): (&mut Client, u64),
        (window, shown): (u32, &WindowShown<'_>),
        opened: Opened,
        looks: (Scale, &Theme),
    ) {
        if !self.has_room(None, shown.pixels) {
            self.refuse(window);
            return;
        }
        if self.windows.try_reserve(1).is_err() {
            self.note(String::from(
                "A RISC OS window could not be shown: there was no memory to follow it.",
            ));
            return;
        }
        let onto = (opened, self.screen);
        match WimpWindow::open(client, endpoint, (window, shown), onto, looks) {
            Ok(open) => {
                self.refused.retain(|&other| other != window);
                let _ = self.windows.try_insert(window, open);
            }
            Err(why) => self.note(format!("A RISC OS window could not be shown: {why}.")),
        }
    }

    /// The bytes its screens and Wimp windows take, but for screen `screen`
    /// and window `window`: what its budget is measured against.
    fn shown_bytes(&self, screen: Option<Context>, window: Option<u32>) -> u64 {
        let screens = self
            .screens
            .iter()
            .filter(|&(&other, _)| Some(other) != screen)
            .map(|(_, shown)| footprint(&shown.geometry()));
        let windows = self
            .windows
            .iter()
            .filter(|&(&other, _)| Some(other) != window)
            .map(|(_, shown)| shown.footprint());
        screens.chain(windows).fold(0u64, u64::saturating_add)
    }

    /// Whether a Wimp window of `pixels` fits its budget beside its screens
    /// and its other windows, window `window` as it was not counted.
    fn has_room(&self, window: Option<u32>, pixels: [u32; 2]) -> bool {
        let wants = u64::from(pixels[0]) * u64::from(pixels[1]) * 4;
        self.shown_bytes(None, window).saturating_add(wants) <= self.screens_most
    }

    /// Wimp window `window` refused for want of room: noted the first time.
    fn refuse(&mut self, window: u32) {
        if self.refused.contains(&window) || self.refused.try_reserve(1).is_err() {
            return;
        }
        self.refused.push(window);
        self.note(String::from(
            "A RISC OS window is larger than its session may show.",
        ));
    }

    /// `window` kept as `context`'s screen, or closed where there is no
    /// room to keep it.
    fn keep_screen(&mut self, client: &mut Client, context: Context, mut window: ScreenWindow) {
        window.debugging(self.debugging.is_some());
        if self.screens.try_reserve(1).is_err() {
            window.close(client);
            self.note(String::from(
                "A screen was closed: there was no memory to keep it.",
            ));
            return;
        }
        if let Ok(Some(old)) = self.screens.try_insert(context, window) {
            old.close(client);
        }
    }

    fn context_ended(
        &mut self,
        around: &mut Around<'_>,
        context: Context,
        ending: Option<String>,
        movable: bool,
        needs: &mut Vec<Need>,
    ) {
        // Room to ask for it is had first, or its end is said as any other's.
        let movable = movable && needs.try_reserve(1).is_ok();
        self.unshown.retain(|&other| other != context);
        self.titles.remove(&context);
        self.tasks.ended(context);
        self.relisted = true;
        self.owe();
        let window = self.screens.remove(&context);
        let ended = self.following(|launches, following| {
            launches.ended(context, ending.as_deref(), movable, following)
        });
        let Some(ended) = ended else {
            if let Some(window) = window {
                window.close(around.client);
            }
            return;
        };
        match (window, ended.relaunched) {
            (Some(window), Some(serial)) => {
                if self.parked.try_reserve(1).is_ok() {
                    if let Ok(Some(old)) = self.parked.try_insert(serial, window) {
                        old.close(around.client);
                    }
                } else {
                    window.close(around.client);
                }
            }
            (Some(window), None) => window.close(around.client),
            (None, _) => {}
        }
        if let Some(again) = ended.again {
            let why = ending.unwrap_or_default();
            needs.push(Need::MachineMode { again, why });
        }
        if ended.ends.is_some() {
            self.ends(ended.ends);
            self.close_screens(around.client);
        }
    }

    /// The session ended for `why`, which is said with the command lines of
    /// the tasks it was running.
    fn ended_for(&mut self, why: Why) {
        let mut said = format!("The session ended: {}.", why.reason());
        for (n, task) in self.tasks.tasks().iter().enumerate() {
            said.push_str(if n == 0 { " It was running " } else { ", " });
            said.push_str(&task.line);
        }
        if !self.tasks.tasks().is_empty() {
            said.push('.');
        }
        app::report(APP_NAME, format_args!("{said}"));
        if matches!(why, Why::Unbelievable(_)) {
            tairix_log::info(&LogSink, tairix_riscos_app::events::WORKER_CONTAINED, &said);
        }
        tairix_log::info(&LogSink, tairix_riscos_app::events::SESSION_ENDED, &said);
        self.note(said);
        self.end(true);
    }

    /// The session's worker let go, every copy its launches kept let go with
    /// it, the session kept where `told`, for the reason its window says.
    fn end(&mut self, told: bool) {
        // The wait-set keys its members by descriptor, so they go before the
        // host's pipes close.
        if self.members.sync(None, false, false).is_err() {
            app::report(APP_NAME, "a session's pipes could not be let go");
        }
        self.let_speaker_go();
        self.drag = None;
        self.tasks.boot_ended();
        self.tasks.clear_busy();
        let was_running = self.running();
        self.stage = Stage::Ended { told };
        self.launches.end();
        self.owe();
        self.just_ended |= was_running;
    }

    /// The panes of the desktop's window `parent` carried along by `event`,
    /// where it is the move the user or the window manager made of it.
    fn carry_panes(&mut self, parent: u64, event: &WindowEvent) {
        let WindowEvent::Moved { dx, dy, .. } = *event else {
            return;
        };
        for pane in self.windows.values_mut() {
            if matches!(pane.opened(), Opened::Pane { attached, .. } if attached == parent) {
                pane.carried((dx, dy));
            }
        }
    }

    /// `handle`, or the first window in front of it that is no pane, [`NONE`]
    /// for none.
    fn in_front_of(&self, handle: u32) -> u32 {
        let mut at = handle;
        for _ in 0..self.windows.len() {
            match self.windows.get(&at) {
                Some(front) if front.opened() != Opened::Own => at = front.placed().in_front,
                _ => return at,
            }
        }
        NONE
    }

    /// The desktop refused, as `errno`, to move Wimp window `window` `by`
    /// pixels across and down: whether it was this session's.
    pub fn move_refused(&mut self, window: u64, errno: Errno, by: (i32, i32)) -> bool {
        let Some(open) = self.windows.values_mut().find(|open| open.id() == window) else {
            return false;
        };
        open.move_refused(errno, by);
        true
    }

    /// The desktop refused to restack Wimp window `window`: whether it was
    /// this session's.
    pub fn restack_refused(&mut self, window: u64) -> bool {
        let Some(open) = self.windows.values_mut().find(|open| open.id() == window) else {
            return false;
        };
        open.restack_refused();
        true
    }

    /// Whether `window`'s desktop window still stands: a pane's goes with the
    /// window it was attached to.
    fn shows(&self, window: &WimpWindow) -> bool {
        match window.opened() {
            Opened::Own | Opened::OnDesktop { .. } => true,
            Opened::Pane { attached, .. } => self.windows.values().any(|by| by.id() == attached),
        }
    }

    /// `window` as its panes are planned from: none for what is drawn on a
    /// backdrop, which is no pane's parent.
    fn held(&self, window: &WimpWindow) -> Option<Held> {
        let was = match window.opened() {
            Opened::Own => Was::Own,
            Opened::Pane {
                parent,
                offset,
                framed,
                ..
            } => Was::Pane {
                parent,
                framed,
                offset,
                alive: self.shows(window),
            },
            Opened::OnDesktop { .. } => return None,
        };
        let (visible, unit) = window.visible();
        Some(Held {
            stood: window.stood(),
            was,
            visible,
            unit,
        })
    }

    /// What a window planned to become `to` opens as: a pane on its parent's
    /// desktop window as it now is, or one of its own where that shows as
    /// none.
    fn opened_as(&self, to: To) -> Opened {
        let To::Pane {
            parent,
            framed,
            offset,
        } = to
        else {
            return Opened::Own;
        };
        self.windows
            .get(&parent)
            .filter(|by| by.opened() == Opened::Own)
            .map_or(Opened::Own, |by| Opened::Pane {
                parent,
                attached: by.id(),
                offset,
                framed,
            })
    }

    /// Its panes opened, attached and placed as the windows behind them now
    /// stand, and every window that stopped being one opened as its own.
    fn settle_panes(&mut self, (client, endpoint): (&mut Client, u64), looks: (Scale, &Theme)) {
        if !core::mem::take(&mut self.panes.owed) {
            return;
        }
        let any = !self.panes.unplaced.is_empty()
            || self
                .windows
                .values()
                .any(|open| open.stood().carried() || matches!(open.opened(), Opened::Pane { .. }));
        if !any {
            return;
        }
        let mut held = Vec::new();
        let mut unplaced = Vec::new();
        if held.try_reserve_exact(self.windows.len()).is_err()
            || unplaced
                .try_reserve_exact(self.panes.unplaced.len())
                .is_err()
        {
            return;
        }
        held.extend(self.windows.values().filter_map(|open| self.held(open)));
        unplaced.extend(
            self.panes
                .unplaced
                .iter()
                .map(|(&handle, shown)| (shown.stood(handle), shown.visible())),
        );
        let Some(steps) = panes::plan(&held, &unplaced) else {
            return;
        };
        let waiting = core::mem::take(&mut self.panes.unplaced);
        for step in steps {
            match step {
                Step::Reopen {
                    handle,
                    to,
                    closing,
                } => {
                    let onto = (self.opened_as(to), self.screen);
                    let reopened = self
                        .windows
                        .get_mut(&handle)
                        .map(|open| open.reopen(client, endpoint, onto, closing));
                    if let Some(Err(why)) = reopened {
                        self.windows.remove(&handle);
                        self.note(format!("A RISC OS window could not be shown: {why}."));
                    }
                }
                Step::Open { handle, to } => {
                    if let Some(shown) = waiting.get(&handle) {
                        let opened = self.opened_as(to);
                        self.open_guest_window(
                            (&mut *client, endpoint),
                            (handle, &shown.as_shown()),
                            opened,
                            looks,
                        );
                    }
                }
                Step::Place { handle, offset } => {
                    if let Some(open) = self.windows.get_mut(&handle) {
                        open.place(client, offset);
                    }
                }
            }
        }
    }

    /// Its Wimp windows' stacking followed both ways, once the desktop's
    /// reports agree: its panes stand with their parents, so each window's
    /// place is taken from the window in front of it that is no pane.
    fn follow_stacking(&mut self, client: &mut Client) {
        if !self
            .windows
            .values()
            .any(|open| open.opened() == Opened::Own && open.placed().restacked.is_some())
        {
            return;
        }
        let mut placed = Vec::new();
        if placed.try_reserve_exact(self.windows.len()).is_err() {
            return;
        }
        placed.extend(
            self.windows
                .values()
                .filter(|open| open.opened() == Opened::Own)
                .map(|open| Placed {
                    in_front: self.in_front_of(open.placed().in_front),
                    ..open.placed()
                }),
        );
        let Some(follows) = stacking::follow(&placed) else {
            return;
        };
        let Self { windows, stage, .. } = self;
        for handle in follows.settled {
            if let Some(open) = windows.get_mut(&handle) {
                open.followed();
            }
        }
        for follow in follows.asks {
            match follow {
                Follow::Ask { handle, behind } => {
                    let (Some(open), Stage::Running(host)) =
                        (windows.get_mut(&handle), &mut *stage)
                    else {
                        continue;
                    };
                    if let Some(asked) = open.ask_open(behind) {
                        host.ask_window(asked);
                    }
                }
                Follow::Restack {
                    handle,
                    anchor,
                    place,
                } => {
                    let ids = windows.get(&handle).zip(windows.get(&anchor));
                    if let Some((open, anchor)) = ids {
                        let _ = client.restack_window(open.id(), anchor.id(), place);
                    }
                }
            }
        }
    }

    /// The desktop refused to make `window`: where it was one of its screens',
    /// that screen let go, and said.
    pub fn screen_refused(&mut self, window: u64, errno: Errno) {
        let refused = self
            .screens
            .iter()
            .find(|(_, screen)| screen.id() == window)
            .map(|(&context, _)| context);
        if let Some(context) = refused {
            self.screens.remove(&context);
            let said =
                format!("A screen's window could not be opened: the desktop refused it ({errno}).");
            tairix_log::info(&LogSink, tairix_riscos_app::events::SCREEN_REFUSED, &said);
            self.note(said);
        }
    }

    /// Every screen window closed, those waiting for a reset's launch too.
    pub fn close_screens(&mut self, client: &mut Client) {
        if let Some(win) = self.debugging.take() {
            win.close(client);
        }
        while let Some((_, window)) = self.screens.pop_first() {
            window.close(client);
        }
        while let Some((_, window)) = self.parked.pop_first() {
            window.close(client);
        }
        while let Some((_, window)) = self.windows.pop_first() {
            window.close(client);
        }
    }

    /// The session ended by the user: its worker let go, its windows closed;
    /// the streams it let go, for the audio worker to close, and the copies
    /// its launches kept, for the file worker.
    #[must_use]
    pub fn close(mut self, client: &mut Client) -> (Closings, Vec<Running>) {
        self.leave_desktop(client);
        self.end(false);
        self.close_screens(client);
        self.close_window(client);
        let released = self.launches.take_released();
        (self.closing, released)
    }

    /// The desktop's bar holds no more of its icons: said once.
    fn bar_full(&mut self) {
        if !core::mem::replace(&mut self.slots.said_full, true) {
            self.note(String::from(
                "The desktop's icon bar has no room for more RISC OS icons: those past it are not shown.",
            ));
        }
    }

    /// The desktop refused slot `slot_id` for want of room on its bar:
    /// whether it was one of this session's.
    pub fn slot_refused(&mut self, slot_id: u64) -> bool {
        if guestbar::session_of(slot_id) != self.id {
            return false;
        }
        if self.slots.bar.refused(slot_id) {
            self.bar_full();
        }
        true
    }

    /// Whether a slot of its was withdrawn since asked, so room may have
    /// come on the desktop's bar for every session's.
    pub fn take_freed(&mut self) -> bool {
        core::mem::take(&mut self.slots.freed)
    }

    /// Room may have come on the desktop's bar: the slots it refused owed
    /// presenting again.
    pub fn room_came(&mut self) {
        self.slots.bar.room_came();
    }

    /// Nothing of its guest's left on the desktop, as it ends: its slots
    /// withdrawn and a menu it had up ended.
    pub fn leave_desktop(&mut self, client: &mut Client) {
        self.slots.withdraw(client);
        self.menu.gone();
        self.settle_menu(client);
    }

    /// The copies its launches kept that it let go since asked, for the file
    /// worker to close.
    pub fn take_released(&mut self) -> Vec<Running> {
        self.launches.take_released()
    }

    /// When a screen next has timed work.
    pub fn due(&self) -> Option<u64> {
        self.screens
            .values()
            .filter_map(ScreenWindow::due)
            .chain(self.repeat_due)
            .min()
    }

    /// The held steps of its nested windows' bars repeated where due at
    /// `now`, each asked of its task, and when the next is due kept.
    fn repeat_nested(&mut self, now: u64, looks: (Scale, &Theme)) {
        let Self {
            windows,
            stage,
            repeat_due,
            ..
        } = self;
        let mut due = None;
        for window in windows.values_mut() {
            if let (Some(asked), Stage::Running(host)) = (window.repeat(now, looks), &mut *stage) {
                host.ask_window(asked);
            }
            due = due.into_iter().chain(window.repeat_due(now)).min();
        }
        *repeat_due = due;
    }

    /// Timed work done at `now`.
    pub fn tick(&mut self, now: u64) {
        for window in self.screens.values_mut() {
            window.tick(now);
        }
    }

    /// One event for one of its windows: whether it was one of its.
    pub fn event(
        &mut self,
        around: &mut Around<'_>,
        event: &WindowEvent,
        needs: &mut Vec<Need>,
    ) -> bool {
        let Some(window_id) = event.window_id() else {
            return false;
        };
        if self.window_id() == Some(window_id) {
            self.own_event(around, event, needs);
            return true;
        }
        if let Some(win) = self.debugging.as_mut().filter(|win| win.owns(window_id)) {
            let looks = around.looks();
            let host = running(&mut self.stage);
            if debugging::event(win, around.client, event, looks, host) {
                self.close_debugger(around.client);
            }
            return true;
        }
        let found = self
            .windows
            .iter()
            .find(|(_, window)| window.id() == window_id)
            .map(|(&handle, _)| handle);
        if let Some(handle) = found {
            let dragged = self.dragged(around.order, handle, event);
            let Some(window) = self.windows.get_mut(&handle) else {
                return false;
            };
            let mut host = running(&mut self.stage);
            self.desktop_keys.follow(event, &mut |input| {
                if let Some(host) = host.as_mut() {
                    host.input(DESKTOP, input);
                }
            });
            let left = match *event {
                WindowEvent::Focus { focused, .. } => !focused,
                WindowEvent::Key { ref key, .. } => wimp_code(key) == Some(ESCAPE),
                _ => false,
            };
            if left && self.menu.dialogue() == Some(handle) {
                self.menu.dialogue_left(handle, &mut |answered| {
                    if let Some(host) = host.as_mut() {
                        host.menu(&answered);
                    }
                });
                if matches!(event, WindowEvent::Key { .. }) {
                    return true;
                }
            }
            if let Some(input) = dragged {
                if let Some(host) = host {
                    host.input(DESKTOP, input);
                }
                return true;
            }
            let looks = (around.order, around.looks());
            let asked = window.event(event, looks, &mut |input| {
                if let Some(host) = host.as_mut() {
                    host.input(DESKTOP, input);
                }
            });
            if let (Some(asked), Some(host)) = (asked, host) {
                host.ask_window(asked);
            }
            self.carry_panes(window_id, event);
            return true;
        }
        let Some(context) = self.screen_of(window_id) else {
            return false;
        };
        let Self { screens, stage, .. } = self;
        let mut host = running(stage);
        let asked = screens.get_mut(&context).and_then(|window| {
            window.event(
                around.client,
                event,
                (around.looks(), around.order),
                &mut |input| {
                    if let Some(host) = host.as_mut() {
                        host.input(context, input);
                    }
                },
            )
        });
        match asked {
            Some(Asked::Close) => self.quit(context),
            Some(Asked::Command(command)) => self.screen_command(around, context, command),
            None => {}
        }
        true
    }

    /// What `event` of Wimp window `handle` gives its guest where the desktop
    /// carries a drag from it, or did as it sent the event, the buttons in
    /// `order`: none for an event that is none of a drag's.
    fn dragged(
        &mut self,
        order: ButtonOrder,
        handle: u32,
        event: &WindowEvent,
    ) -> Option<GuestInput> {
        let mut drag = self.drag.as_mut().filter(|drag| drag.window() == handle);
        let (action, given) = match *event {
            WindowEvent::HostedDrag {
                at, over, action, ..
            } => {
                if let Some(drag) = &mut drag {
                    drag.moved(at);
                }
                let shown = |id| {
                    let mut windows = self.windows.iter();
                    windows
                        .find(|(_, window)| window.id() == id)
                        .map(|(&handle, _)| handle)
                };
                (action, Some((at, carried::under(over, self.id, shown))))
            }
            WindowEvent::Pointer {
                action: action @ PointerAction::Cancelled,
                ..
            } if drag.is_some() => (action, None),
            _ => return None,
        };
        let buttons = self.windows.get_mut(&handle)?.acted(order, action);
        given.map_or_else(
            || self.drag.as_ref().map(Carried::taken),
            |(at, over)| Some(carried::pointer(at, over, buttons)),
        )
    }

    fn screen_command(
        &mut self,
        around: &mut Around<'_>,
        context: Context,
        command: ScreenCommand,
    ) {
        match command {
            ScreenCommand::FullScreen => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.toggle_fullscreen(around.client);
                }
            }
            ScreenCommand::Scaling(scaling) => {
                if let Some(window) = self.screens.get_mut(&context) {
                    window.scale(scaling);
                }
            }
            ScreenCommand::Pause => {
                let paused = !self.tasks.is_paused(context);
                self.pause(context, paused);
            }
            ScreenCommand::Debugger => self.open_debugger(around),
            ScreenCommand::Reset => {
                if self.launches.reset(context) {
                    self.quit(context);
                } else {
                    self.note(String::from(
                        "A program could not be reset: there was no memory to follow it.",
                    ));
                }
            }
        }
    }

    /// Its debugger opened, its probe put on the session; brought forward
    /// where it is open.
    fn open_debugger(&mut self, around: &mut Around<'_>) {
        if let Some(win) = &self.debugging {
            let _ = around.client.activate_window(win.id());
            return;
        }
        let Stage::Running(host) = &mut self.stage else {
            self.note(String::from(
                "The debugger could not open: the session is not running.",
            ));
            return;
        };
        let looks = around.looks();
        let opened = debugging::open(
            (around.client, around.endpoint, around.desktop, looks),
            &self.tasks.title(),
            host,
        );
        match opened {
            Ok(win) => {
                self.debugging = Some(win);
                for screen in self.screens.values_mut() {
                    screen.debugging(true);
                }
            }
            Err(why) => self.note(format!("The debugger could not open: {why}.")),
        }
    }

    /// The desktop refused `refused`: its debugger window's create lets the
    /// debugger go, and why said; its dialog's is answered by the window.
    /// Whether it was either's.
    pub fn debugger_refused(&mut self, client: &mut Client, refused: &Refused) -> bool {
        let refusal = self
            .debugging
            .as_mut()
            .map_or(Refusal::Other, |win| win.desktop_refused(refused));
        if refusal == Refusal::Window {
            self.close_debugger(client);
            self.note(format!(
                "The debugger could not open: the desktop refused it ({}).",
                refused.errno
            ));
        }
        refusal != Refusal::Other
    }

    /// Its debugger could not be drawn, `err` the desktop's refusal: closed,
    /// and why said.
    fn debugger_lost(&mut self, client: &mut Client, err: Errno) {
        self.close_debugger(client);
        self.note(format!(
            "The debugger was closed: it could not be drawn ({err})."
        ));
    }

    /// Its debugger closed, the probe taken off where the session runs.
    fn close_debugger(&mut self, client: &mut Client) {
        let Some(win) = self.debugging.take() else {
            return;
        };
        let host = running(&mut self.stage);
        debugging::close(win, client, host);
        for screen in self.screens.values_mut() {
            screen.debugging(false);
        }
    }

    fn pause(&mut self, context: Context, paused: bool) {
        let Stage::Running(host) = &mut self.stage else {
            return;
        };
        if host.pause(context, paused) {
            self.tasks.paused(context, paused);
            if let Some(window) = self.screens.get_mut(&context) {
                window.paused(paused);
            }
            self.owe();
        }
    }

    fn quit(&mut self, context: Context) {
        self.launches.seen(context);
        if let Stage::Running(host) = &mut self.stage {
            host.quit(context);
        }
    }

    fn quit_task(&mut self, context: Context) {
        self.launches.seen(context);
        if let Stage::Running(host) = &mut self.stage {
            host.quit_task(context);
        }
    }

    fn own_event(&mut self, around: &mut Around<'_>, event: &WindowEvent, needs: &mut Vec<Need>) {
        let mut damage = Region::new();
        match *event {
            WindowEvent::Pointer { x, y, action, .. } => {
                for input in pointer_input_events(action, pointer_point(x, y)) {
                    if let Some(command) = self.tasks.on_input(&input, around.looks(), &mut damage)
                    {
                        match command {
                            Command::Pause(context, paused) => self.pause(context, paused),
                            Command::Quit(context) => self.quit(context),
                            Command::QuitTask(context) => self.quit_task(context),
                            command => needs.push(Need::Command(command)),
                        }
                    }
                }
            }
            WindowEvent::Scrolled { dx, dy, .. } => {
                let input = tairix_input::InputEvent::PointerScrolled { dx, dy };
                self.tasks.on_input(&input, around.looks(), &mut damage);
            }
            _ => {}
        }
        if let Some(window) = &mut self.window {
            window.told(event);
            window.owe_parts(&damage);
        }
    }

    /// Its guest's menu as last told followed by the desktop's chain, once a
    /// turn however often it was told, and the window lent to the chain left
    /// where the chain puts it.
    fn settle_menu(&mut self, client: &mut Client) {
        let Self {
            menu,
            slots,
            windows,
            stage,
            ..
        } = self;
        let mut host = running(stage);
        let mut desk = MenuDesk {
            client,
            slots,
            windows,
        };
        let settled = menu.settle(&mut desk, &mut |answered| {
            if let Some(host) = host.as_mut() {
                host.menu(&answered);
            }
        });
        let lent = menu.lent();
        for (&handle, window) in windows.iter_mut() {
            window.lend(Some(handle) == lent);
        }
        let said = match settled {
            Ok(()) => return,
            Err(Unfollowed::Cut) => {
                return self.aside(String::from(
                    "A RISC OS menu has more rows than a menu shows: those past them are not shown.",
                ));
            }
            Err(Unfollowed::Unopened(err)) => {
                format!("A RISC OS menu could not be shown ({err}).")
            }
            Err(Unfollowed::NoMemory) => {
                String::from("A RISC OS menu could not be shown: there was no memory to follow it.")
            }
        };
        self.note(said);
    }

    /// What the desktop's `event` says of its guest's menu chain, answered
    /// to the guest: whether it was one of the chain's.
    pub fn menu_event(&mut self, client: &mut Client, event: &WindowEvent) -> bool {
        let Self {
            menu,
            slots,
            windows,
            stage,
            ..
        } = self;
        let mut host = running(stage);
        let mut desk = MenuDesk {
            client,
            slots,
            windows,
        };
        menu.event(event, &mut desk, &mut |answered| {
            if let Some(host) = host.as_mut() {
                host.menu(&answered);
            }
        })
    }

    /// The text `owner`'s chain `open_id` had committed, where it is its
    /// guest's menu's: answered to the guest with its row's choice. Whether
    /// it was.
    pub fn menu_text(&mut self, owner: MenuOwner, open_id: u64, text: Option<&str>) -> bool {
        let Self { menu, stage, .. } = self;
        let mut host = running(stage);
        menu.text(owner, open_id, text, &mut |answered| {
            if let Some(host) = host.as_mut() {
                host.menu(&answered);
            }
        })
    }

    /// The desktop refused `asked` of chain `open_id`, where it is its guest
    /// menu's: the guest answered as the refusal leaves it. Whether it was.
    pub fn menu_refused(&mut self, open_id: u64, asked: MenuRefused) -> bool {
        let Self { menu, stage, .. } = self;
        let mut host = running(stage);
        menu.refused(open_id, asked, &mut |answered| {
            if let Some(host) = host.as_mut() {
                host.menu(&answered);
            }
        })
    }

    /// The window `window` held back a present for a frame that came back.
    pub fn frame_returned(&mut self, client: &mut Client, window: u64) {
        if let Some(win) = self.debugging.as_mut().filter(|win| win.owns(window)) {
            if let Err(err) = win.frame_returned(client, window) {
                self.debugger_lost(client, err);
            }
            return;
        }
        if let Some(own) = self.window.as_mut().filter(|own| own.id() == window) {
            own.frame_returned(client);
            return;
        }
        if let Some(screen) = self
            .screens
            .values_mut()
            .find(|screen| screen.id() == window)
        {
            screen.present_deferred(client);
            return;
        }
        if let Some(shown) = self.windows.values_mut().find(|shown| shown.id() == window) {
            shown.frame_returned(client);
        }
    }

    /// The desktop refused a resize of `window`.
    pub fn resize_refused(&mut self, window: u64) {
        let note = self
            .screens
            .values_mut()
            .find(|screen| screen.id() == window)
            .and_then(ScreenWindow::view_refused);
        if let Some(note) = note {
            self.note(note);
        }
    }

    /// Everything owed painted and presented; an ended session's screens
    /// closed.
    pub fn paint(&mut self, around: &mut Around<'_>) {
        let (scale, theme) = around.looks();
        if matches!(self.stage, Stage::Ended { .. }) {
            self.close_screens(around.client);
            self.leave_desktop(around.client);
        }
        let looks = around.looks();
        self.repeat_nested(around.now, looks);
        self.settle_panes((&mut *around.client, around.endpoint), looks);
        self.settle_menu(around.client);
        self.slots
            .follow((&mut *around.client, around.endpoint), &self.windows);
        self.follow_stacking(around.client);
        let notes: Vec<String> = self
            .screens
            .values_mut()
            .filter_map(|screen| screen.paint(around.client, (scale, theme)))
            .collect();
        for note in notes {
            self.note(note);
        }
        for window in self.windows.values_mut() {
            window.paint(around.client, looks);
        }
        let presented = self
            .debugging
            .as_mut()
            .map(|win| win.present(around.client, (scale, theme)));
        if let Some(Err(err)) = presented {
            self.debugger_lost(around.client, err);
        }
        if let Some(window) = &mut self.window {
            window.point_busy(around.client, self.tasks.any_busy());
            window.paint(around.client, looks, &mut self.tasks);
        }
    }

    /// The desktop's look changed: everything painted again, and the
    /// debugger's look asked again where it reads more or less.
    pub fn relook(&mut self, client: &mut Client, looks: (Scale, &Theme)) {
        self.owe();
        for window in self.windows.values_mut() {
            window.relook(looks);
        }
        let Some(win) = self.debugging.as_mut() else {
            return;
        };
        if let Some(ask) = win.relook(client, looks) {
            let host = running(&mut self.stage);
            debugging::relay(win, ask, host);
        }
    }
}
