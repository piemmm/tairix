//! Host tests of one seat wake's drain: who receives each queued event, and
//! what is left queued for the next holder.

use crate::menu_tests::{guest_model, APP};
use crate::tests::MENU_CLIENT;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::input::{KeyInput, KeyValue, Modifiers as AbiModifiers, NamedKeyCode, PhysicalKey};
use tairix_abi::time::Duration64;
use tairix_abi::window_ipc::MenuOwner;
use tairix_abi::window_ipc::{
    AppBarClick, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuRow, AppMenuSymbol,
    BundleRunPath, DocumentName, DragItems, DropTarget, KeyboardMode,
};
use tairix_abi::Errno;
use tairix_greeter::{Asking, Courier, Ticket, Verdict};
use tairix_icon::IconKind;
use tairix_taskbar::TaskbarResponse;
use tairix_window::DragConclusion;
use tairix_wm::{Compositor, InputEvent, InputResponse, Point};

use crate::capture::{BarPart, CaptureController, CaptureWork};
use crate::clipboard::SessionClipboard;
use crate::drag::{DragEnd, DragPlace, DragSurface, ItemsEnd, OwedReport, SlotAnswer};
use crate::drain::{
    adopt_unlocks, drain_authorising, drain_away, drain_locked, Routed, Seat, SeatDrain,
    SeatRouter, SeatWake,
};
use crate::elevate::{
    AuthorisePrompt, Elevation, Elevator, PromptOutcome, Request as AuthoriseRequest,
};
use crate::keyboard::{KeyInputChannel, KeyRepeat, KeyboardInputSource};
use crate::lock::{LockOutcome, ScreenLock, UnlockAnswer};
use crate::menu::{open_desktop_menu, ChainAnswer, ChainOutcome, ChainOwner, MenuChain};
use crate::saver::Waking;
use crate::shell::{DesktopShell, ShellOutcome, Timed};
use crate::tests::{
    app_slot_point, chain_geometry_over, compositor, connected_network, moved, opaque_window,
    open_bar_chain, shell, MemoryInput, ScriptedUnlocker, PRIMARY_PRESS, PRIMARY_RELEASE,
    SECONDARY_PRESS, SECONDARY_RELEASE,
};
use crate::windows::chain_geometry;

/// The session program, reduced to what a drain hands it: it opens the icon
/// bar's menus as the real one does and records everything else.
struct Program {
    routed: Vec<(Timed<ShellOutcome>, Option<KeyInput>)>,
    settles: usize,
    /// Routing an outcome this accepts locks the screen.
    lock_on: fn(&ShellOutcome) -> bool,
    /// What routing an outcome decides about the session.
    decide: fn(&ShellOutcome) -> Routed,
    /// Whether the session authority lets the session step aside.
    switch_accepted: bool,
    /// What every icon-bar slot does with a dragged file: `None` claims
    /// nothing.
    target: Option<DropTarget>,
    /// Every report the drain handed over.
    reports: Vec<OwedReport>,
    /// Every drag the drain handed back, in the order it ended.
    drags: Vec<DragEnd>,
    /// How many times a place was resolved into what is there.
    surfaces_built: usize,
    /// How many times the secure attention key reached the router.
    attended: usize,
}

impl Program {
    fn new() -> Self {
        Self {
            routed: Vec::new(),
            settles: 0,
            lock_on: |_| false,
            decide: |_| Routed::Continue,
            switch_accepted: false,
            target: None,
            reports: Vec::new(),
            drags: Vec::new(),
            surfaces_built: 0,
            attended: 0,
        }
    }

    fn outcomes(&self) -> Vec<&ShellOutcome> {
        self.routed
            .iter()
            .map(|(outcome, _)| &outcome.value)
            .collect()
    }
}

impl SeatRouter for Program {
    fn route(
        &mut self,
        seat: &mut Seat<'_>,
        outcome: Timed<ShellOutcome>,
        key: Option<KeyInput>,
        _now_ns: u64,
    ) -> Routed {
        if let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(request)) = &outcome.value {
            let request = request.clone();
            let opened = {
                let geom = chain_geometry(seat.shell.session(), seat.compositor);
                open_desktop_menu(
                    seat.menu,
                    ChainOwner::Bar(request.subject),
                    request.model,
                    request.placement,
                    seat.lock.is_locked(),
                    &geom,
                )
            };
            assert!(opened.is_ok(), "the bar's menu opens");
            assert!(
                seat.shell
                    .present_menu_chain(seat.compositor, seat.menu, None),
                "a plate drawn"
            );
        }
        if (self.lock_on)(&outcome.value) {
            assert!(seat
                .lock
                .engage(("ann", "ann"), seat.shell, seat.compositor));
        }
        let decided = (self.decide)(&outcome.value);
        self.routed.push((outcome, key));
        decided
    }

    fn settle_chain(&mut self, seat: &mut Seat<'_>, answered: &mut Vec<ShellOutcome>, now_ns: u64) {
        self.settles += 1;
        let _ = seat
            .shell
            .present_menu_chain(seat.compositor, seat.menu, None);
        let scale = seat.compositor.scale();
        for (owner, answer) in seat.menu.take_answers() {
            if owner == ChainOwner::Capture {
                let _ = seat.capture.menu_answered(&answer);
                continue;
            }
            if let (
                ChainOwner::Bar(subject),
                ChainAnswer::Ended(ChainOutcome::Chosen(item)) | ChainAnswer::Repeated(item),
            ) = (owner, answer)
            {
                if let Some(response) = seat
                    .shell
                    .session_mut()
                    .taskbar_mut()
                    .menu_chosen(&subject, item, now_ns, scale)
                {
                    answered.push(ShellOutcome::Taskbar(response));
                }
            }
        }
    }

    fn step_aside(&mut self, _seat: &mut Seat<'_>) -> bool {
        self.switch_accepted
    }

    fn drag_place(&mut self, seat: &mut Seat<'_>, at: Point) -> DragPlace {
        let scale = seat.compositor.scale();
        match seat.shell.session().taskbar().app_slot_at(at, scale) {
            Some(index) => DragPlace::Slot { index },
            None => DragPlace::Nothing,
        }
    }

    fn drag_surface(&mut self, _seat: &mut Seat<'_>, place: DragPlace) -> DragSurface {
        self.surfaces_built += 1;
        match place {
            DragPlace::Slot { index } => DragSurface::Slot {
                index,
                answer: self
                    .target
                    .map(|target| SlotAnswer::Opens(alloc::boxed::Box::new(target))),
            },
            _ => DragSurface::Nothing,
        }
    }

    fn report_drag(&mut self, _seat: &mut Seat<'_>, report: OwedReport) {
        self.reports.push(report);
    }

    fn settle_drag(&mut self, _seat: &mut Seat<'_>, ended: DragEnd, _now_ns: u64) {
        self.drags.push(ended);
    }

    fn attend(&mut self, _seat: &mut Seat<'_>, _now_ns: u64) {
        self.attended += 1;
    }
}

/// A keyboard channel yielding queued records, then `fault` forever once
/// they are gone, if one is set.
struct Keys {
    records: VecDeque<[u8; KeyInput::WIRE_LEN]>,
    fault: Option<Errno>,
}

impl KeyInputChannel for Keys {
    fn next_record(&mut self) -> Result<Option<[u8; KeyInput::WIRE_LEN]>, Errno> {
        match self.records.pop_front() {
            Some(record) => Ok(Some(record)),
            None => self.fault.map_or(Ok(None), Err),
        }
    }
}

const NO_REPEAT: KeyRepeat = KeyRepeat {
    delay: Duration64::from_millis(500),
    interval: None,
};

fn keyboard(records: &[KeyInput]) -> KeyboardInputSource<Keys> {
    KeyboardInputSource::new(
        Keys {
            records: records.iter().map(KeyInput::to_le_bytes).collect(),
            fault: None,
        },
        NO_REPEAT,
    )
}

fn queued_keys(keyboard: &KeyboardInputSource<Keys>) -> usize {
    keyboard.channel().records.len()
}

// Which key typed it is not what a drain reads.
fn char_key(c: char) -> KeyInput {
    KeyInput::Pressed {
        key: Some(KeyValue::Char(c)),
        modifiers: AbiModifiers::default(),
        physical: PhysicalKey::A,
    }
}

fn named_key(named: NamedKeyCode) -> KeyInput {
    KeyInput::Pressed {
        key: Some(KeyValue::Named(named)),
        modifiers: AbiModifiers::default(),
        physical: PhysicalKey::A,
    }
}

/// The left Shift key going down (`held`) or coming up.
fn shift_held(held: bool) -> KeyInput {
    let modifiers = AbiModifiers {
        shift: held,
        ..AbiModifiers::default()
    };
    let physical = PhysicalKey::LEFT_SHIFT;
    if held {
        KeyInput::Pressed {
            key: None,
            modifiers,
            physical,
        }
    } else {
        KeyInput::Released {
            key: None,
            modifiers,
            physical,
        }
    }
}

/// The desktop and the seat's other holders, as one wake finds them.
struct Desk {
    shell: DesktopShell,
    comp: Compositor,
    menu: MenuChain,
    lock: ScreenLock,
    clipboard: SessionClipboard<()>,
    capture: CaptureController,
}

impl Desk {
    fn new((shell, comp): (DesktopShell, Compositor)) -> Self {
        Self {
            shell,
            comp,
            menu: MenuChain::new(),
            lock: ScreenLock::new(),
            clipboard: SessionClipboard::new(()),
            capture: CaptureController::new(tairix_wallpaper::CaptureSettings::default()),
        }
    }

    fn seat(&mut self) -> Seat<'_> {
        Seat {
            shell: &mut self.shell,
            compositor: &mut self.comp,
            menu: &mut self.menu,
            lock: &mut self.lock,
            clipboard: &mut self.clipboard,
            capture: &mut self.capture,
        }
    }

    fn wake(
        &mut self,
        pointer: &mut MemoryInput,
        keys: &mut KeyboardInputSource<Keys>,
        program: &mut Program,
    ) -> Result<SeatWake, Errno> {
        SeatDrain::new().wake(&mut self.seat(), pointer, keys, program, 0)
    }
}

/// A broker that holds every password it is asked about, and answers the
/// oldest with the next scripted verdict once the loop collects.
#[derive(Default)]
struct Broker {
    verdicts: VecDeque<Verdict>,
    offered: Vec<String>,
    held: VecDeque<Ticket>,
}

impl Courier for Broker {
    type Answer = UnlockAnswer;

    fn send(&mut self, ticket: Ticket, _account: &str, password: &str) -> Result<(), Self::Answer> {
        self.offered.push(String::from(password));
        self.held.push_back(ticket);
        Ok(())
    }

    fn receive(&mut self) -> Option<Self::Answer> {
        let ticket = self.held.pop_front()?;
        Some(UnlockAnswer::of(
            ticket,
            self.verdicts.pop_front().unwrap_or(Verdict::Refused),
        ))
    }
}

/// A broker answering `verdicts` in turn.
fn broker(verdicts: &[Verdict]) -> Asking<Broker> {
    Asking::new(Broker {
        verdicts: verdicts.iter().copied().collect(),
        ..Broker::default()
    })
}

/// `password` typed at the lock and submitted. The fixture sends presses
/// alone, so a password must not repeat a key back to back.
fn typed_password(password: &str) -> Vec<KeyInput> {
    password
        .chars()
        .map(char_key)
        .chain(core::iter::once(named_key(NamedKeyCode::Enter)))
        .collect()
}

/// The *New window* row every slot of [`bar_desktop`] declares.
fn new_window() -> AppMenuItemId {
    AppMenuItemId::new(tairix_window::QUIT_ROW + 1).expect("non-zero")
}

/// A desktop with one application slot whose declared menu carries
/// *New window*.
fn bar_desktop() -> (DesktopShell, Compositor) {
    let bar = tairix_window::declaration(
        0,
        AppBarClick::Open,
        &[AppMenuRow::Item(AppMenuItem::new(
            new_window(),
            AppMenuLabel::new("New window").expect("short"),
            AppMenuSymbol::NewWindow,
        ))],
    )
    .expect("the convention fits");
    let mut shell = shell();
    let mut comp = compositor();
    shell.set_apps(
        &mut comp,
        vec![tairix_taskbar::AppSlot::new(
            tairix_abi::ProcId::from_raw([0x7E; 16]),
            "Terminal",
            IconKind::AppBundle,
        )
        .with_declaration(bar.menu, bar.click)],
    );
    (shell, comp)
}

/// The slot, and where its menu draws the *New window* row, read off a twin
/// desktop the way the vertical's script reconstructs it.
fn slot_and_row() -> (Point, Point) {
    let (mut twin, mut comp) = bar_desktop();
    let slot = app_slot_point(&twin, 0);
    twin.handle(moved(slot.x, slot.y), &mut comp, 0);
    let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(asked)) =
        twin.handle(SECONDARY_PRESS, &mut comp, 0)
    else {
        panic!("a secondary press on a declared slot asked for no menu");
    };
    let theme = twin.session().floating_theme().clone();
    let geom = chain_geometry_over(&comp, &theme);
    let (_, row) = open_bar_chain(&mut twin, &mut comp, asked, "New window", &geom);
    (slot, row)
}

/// The events that right-click the slot, opening its menu.
fn open_menu(slot: Point) -> [InputEvent; 3] {
    [moved(slot.x, slot.y), SECONDARY_PRESS, SECONDARY_RELEASE]
}

/// A desktop with an application slot, and a window whose content holds a
/// primary press — what a drag begins from.
fn pressed_desk() -> (Desk, tairix_wm::WindowId) {
    let mut desk = Desk::new(bar_desktop());
    let window = opaque_window(&mut desk.comp, Point::new(100, 100), 120, 80);
    let _ = desk.shell.handle(moved(150, 140), &mut desk.comp, 0);
    let _ = desk.shell.handle(PRIMARY_PRESS, &mut desk.comp, 0);
    (desk, window)
}

/// One openable file, `notes.txt`.
pub(crate) fn notes() -> DragItems {
    DragItems::new(
        DocumentName::new("notes.txt").expect("a valid name"),
        1,
        true,
        [tairix_abi::window_ipc::DragPicture {
            icon: tairix_abi::window_ipc::IconAsset::new("text").expect("a valid asset id"),
            from: None,
            own: None,
        }],
    )
    .expect("one file")
}

/// The target the program's slots offer a dragged file to.
fn editor() -> DropTarget {
    DropTarget {
        run_path: BundleRunPath::new("/System/Applications/textedit.app/Run")
            .expect("a valid path"),
        writes_documents: true,
    }
}

/// A drag is a press carried on: it begins only from the window holding one,
/// and then the drain is its until that press comes up — the release over a
/// slot that takes the file drops it there, and what follows is the shell's.
#[test]
fn a_carried_drag_is_the_drains_until_its_press_comes_up() {
    let (mut desk, window) = pressed_desk();
    let other = opaque_window(&mut desk.comp, Point::new(300, 100), 40, 40);
    assert_eq!(
        desk.shell.begin_drag(&mut desk.comp, 7, other, notes()),
        Err(Errno::PermissionDenied),
        "no press is held there"
    );
    desk.shell
        .begin_drag(&mut desk.comp, 7, window, notes())
        .expect("the held press carries on");
    let slot = app_slot_point(&desk.shell, 0);
    let mut pointer = MemoryInput::new(&[moved(slot.x, slot.y), PRIMARY_RELEASE, moved(1, 1)]);
    let mut program = Program::new();
    program.target = Some(editor());

    assert_eq!(
        desk.wake(&mut pointer, &mut keyboard(&[]), &mut program),
        Ok(SeatWake::Served { carried: true })
    );
    assert_eq!(
        program.drags,
        [DragEnd::Items(ItemsEnd {
            source: 7,
            ended: DragConclusion::Application(alloc::boxed::Box::new(editor())),
            refused: None,
            offer: None,
        })]
    );
    assert!(!desk.shell.drag_active());
    assert_eq!(
        pointer.remaining(),
        0,
        "the motion after the drop is the shell's"
    );
    assert!(
        program.routed.iter().all(|(outcome, _)| !matches!(
            outcome.value,
            ShellOutcome::WindowManager(InputResponse::ClientPointerReleased { .. })
        )),
        "the window never sees the release it lent the drag"
    );
}

/// A wake whose last event ends a move still reports the pointer carried: its
/// motion moved the window, so the cursor plane goes with that frame. A wake of
/// free motion carries nothing.
#[test]
fn a_wake_that_ends_a_move_reports_the_pointer_carried() {
    let (mut desk, _) = pressed_desk();
    assert!(desk.shell.begin_move(&desk.comp));
    let mut pointer = MemoryInput::new(&[moved(160, 150), moved(170, 160), PRIMARY_RELEASE]);
    let mut program = Program::new();
    assert_eq!(
        desk.wake(&mut pointer, &mut keyboard(&[]), &mut program),
        Ok(SeatWake::Served { carried: true })
    );
    assert!(!desk.shell.pointer_carries(), "the release let it go");

    let mut pointer = MemoryInput::new(&[moved(10, 10), moved(12, 12)]);
    assert_eq!(
        desk.wake(&mut pointer, &mut keyboard(&[]), &mut program),
        Ok(SeatWake::Served { carried: false })
    );
}

/// A burst of motion over one slot resolves what the slot does once, as the
/// pointer arrives; only arriving somewhere else resolves again.
#[test]
fn a_drag_resolves_a_place_once_as_the_pointer_arrives_on_it() {
    let (mut desk, window) = pressed_desk();
    desk.shell
        .begin_drag(&mut desk.comp, 7, window, notes())
        .expect("carried");
    let slot = app_slot_point(&desk.shell, 0);
    let mut pointer = MemoryInput::new(&[
        moved(slot.x, slot.y),
        moved(slot.x + 1, slot.y),
        moved(slot.x + 2, slot.y),
        moved(slot.x + 1, slot.y + 1),
    ]);
    let mut program = Program::new();
    program.target = Some(editor());
    assert_eq!(
        desk.wake(&mut pointer, &mut keyboard(&[]), &mut program),
        Ok(SeatWake::Served { carried: true })
    );
    assert_eq!(program.surfaces_built, 1);

    let mut pointer = MemoryInput::new(&[moved(1, 1), moved(2, 1), moved(slot.x, slot.y)]);
    assert_eq!(
        desk.wake(&mut pointer, &mut keyboard(&[]), &mut program),
        Ok(SeatWake::Served { carried: true })
    );
    assert_eq!(
        program.surfaces_built, 3,
        "off the slot once, and back once"
    );
}

/// A drop on nothing that takes the file ends with no target, and `Escape`
/// ends a drag where it is.
#[test]
fn a_drag_ends_with_nothing_dropped_off_a_taker_or_on_escape() {
    let (mut desk, window) = pressed_desk();
    desk.shell
        .begin_drag(&mut desk.comp, 7, window, notes())
        .expect("carried");
    let slot = app_slot_point(&desk.shell, 0);
    let mut program = Program::new();
    let mut pointer = MemoryInput::new(&[moved(slot.x, slot.y), PRIMARY_RELEASE]);
    let _ = desk.wake(&mut pointer, &mut keyboard(&[]), &mut program);
    assert_eq!(
        program.drags,
        [DragEnd::Items(ItemsEnd {
            source: 7,
            ended: DragConclusion::Nothing,
            refused: None,
            offer: None,
        })],
        "the slot claims nothing"
    );

    let (mut desk, window) = pressed_desk();
    desk.shell
        .begin_drag(&mut desk.comp, 9, window, notes())
        .expect("carried");
    let mut program = Program::new();
    program.target = Some(editor());
    let mut pointer = MemoryInput::new(&[moved(slot.x, slot.y)]);
    let _ = desk.wake(
        &mut pointer,
        &mut keyboard(&[named_key(NamedKeyCode::Escape)]),
        &mut program,
    );
    assert_eq!(
        program.drags,
        [DragEnd::Items(ItemsEnd {
            source: 9,
            ended: DragConclusion::Nothing,
            refused: None,
            offer: None,
        })]
    );
    assert!(program.reports.is_empty(), "a slot is never reported");
}

/// Under load a right-click on a slot and the click on the row of the menu
/// it asks for arrive in one wake: the row click is the chain's, because the
/// grab begins at the press that opens it, not at the frame that draws it.
#[test]
fn a_row_click_queued_behind_the_press_that_opens_a_bar_menu_is_the_chains() {
    let (slot, row) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let mut pointer = MemoryInput::new(
        &[
            &open_menu(slot)[..],
            &[moved(row.x, row.y), PRIMARY_PRESS, PRIMARY_RELEASE],
        ]
        .concat(),
    );
    let mut program = Program::new();

    let woke = desk.wake(&mut pointer, &mut keyboard(&[]), &mut program);

    assert_eq!(woke, Ok(SeatWake::Served { carried: false }));
    assert_eq!(pointer.remaining(), 0);
    assert!(!desk.menu.is_open(), "the chosen row closed the chain");
    assert!(
        matches!(
            program.outcomes().last(),
            Some(ShellOutcome::Taskbar(TaskbarResponse::AppMenuChosen { item, .. }))
                if *item == new_window()
        ),
        "the queued click chose the row it was aimed at: {:?}",
        program.outcomes()
    );
}

/// A chain dismissed part-way through a wake hands the rest of the pointer
/// queue to the shell in that same wake; the dismissing press is consumed.
#[test]
fn input_behind_the_press_that_dismisses_a_chain_reaches_the_shell() {
    let (slot, _) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let window = opaque_window(&mut desk.comp, Point::new(200, 200), 300, 300);
    let mut pointer = MemoryInput::new(
        &[
            &open_menu(slot)[..],
            &[
                moved(250, 250),
                PRIMARY_PRESS,
                PRIMARY_RELEASE,
                moved(260, 260),
                PRIMARY_PRESS,
            ],
        ]
        .concat(),
    );
    let mut program = Program::new();

    let woke = desk.wake(&mut pointer, &mut keyboard(&[]), &mut program);

    assert_eq!(woke, Ok(SeatWake::Served { carried: false }));
    assert!(
        !desk.menu.is_open(),
        "the press outside dismissed the chain"
    );
    assert_eq!(pointer.remaining(), 0);
    let activations: Vec<_> = program
        .outcomes()
        .into_iter()
        .filter(|outcome| {
            matches!(
                outcome,
                ShellOutcome::WindowManager(InputResponse::Activated { window: w, .. })
                    if *w == window
            )
        })
        .collect();
    assert_eq!(
        activations.len(),
        1,
        "only the press after the dismissal reached the window: {:?}",
        program.outcomes()
    );
}

/// The chain is brought into line with the screen once per phase that
/// changed it, not once per event.
#[test]
fn a_chain_settles_once_per_drain_phase() {
    let (slot, row) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let mut pointer = MemoryInput::new(
        &[
            &open_menu(slot)[..],
            &[
                moved(row.x - 4, row.y),
                moved(row.x - 2, row.y),
                moved(row.x, row.y),
                PRIMARY_PRESS,
                PRIMARY_RELEASE,
            ],
        ]
        .concat(),
    );
    let mut program = Program::new();

    desk.wake(&mut pointer, &mut keyboard(&[]), &mut program)
        .expect("in-memory sources do not fault");

    assert_eq!(program.settles, 1, "five chain events, one settle");
}

/// Input behind the event that locks the screen stays queued for the lock's
/// own drain; none of it reaches the shell.
#[test]
fn input_behind_the_event_that_locks_waits_for_the_lock() {
    let mut desk = Desk::new((shell(), compositor()));
    let window = opaque_window(&mut desk.comp, Point::new(200, 200), 300, 300);
    let mut pointer = MemoryInput::new(&[moved(250, 250), PRIMARY_PRESS, PRIMARY_RELEASE]);
    let mut keys = keyboard(&[char_key('p')]);
    let mut program = Program::new();
    program.lock_on = |outcome| {
        matches!(
            outcome,
            ShellOutcome::WindowManager(InputResponse::Activated { .. })
        )
    };

    let woke = desk.wake(&mut pointer, &mut keys, &mut program);

    assert_eq!(woke, Ok(SeatWake::Served { carried: false }));
    assert!(desk.lock.is_locked());
    assert_eq!(pointer.remaining(), 1, "the release waits for the lock");
    assert_eq!(queued_keys(&keys), 1, "so does the key");
    assert!(matches!(
        program.outcomes().last(),
        Some(ShellOutcome::WindowManager(InputResponse::Activated { window: w, .. }))
            if *w == window
    ));
}

/// Each key is the shell's only while the shell holds the seat: a key that
/// locks the screen keeps the next from the focused window.
#[test]
fn a_key_that_locks_the_screen_keeps_the_next_from_the_shell() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[char_key('l'), char_key('p')]);
    let mut program = Program::new();
    program.lock_on = |_| true;

    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");

    assert_eq!(program.routed.len(), 1);
    assert_eq!(program.routed[0].1, Some(char_key('l')));
    assert_eq!(queued_keys(&keys), 1, "the second key waits for the lock");
}

/// A pointer outcome reaches the router timed by when its device reported it,
/// however late the wake, so the desktop pairs a double-click by the user's
/// gap and not the drain's; a key states no time, so it is timed by the wake.
#[test]
fn a_wake_routes_each_outcome_at_the_time_of_its_input() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut pointer = MemoryInput::timed(&[
        (moved(250, 250), 5),
        (PRIMARY_PRESS, 7),
        (PRIMARY_RELEASE, 9),
    ]);
    let mut keys = keyboard(&[char_key('a')]);
    let mut program = Program::new();

    SeatDrain::new()
        .wake(
            &mut desk.seat(),
            &mut pointer,
            &mut keys,
            &mut program,
            1_000,
        )
        .expect("in-memory sources do not fault");

    assert_eq!(
        program.routed[1].0.value,
        ShellOutcome::WindowManager(InputResponse::DesktopPressed)
    );
    let times: Vec<u64> = program
        .routed
        .iter()
        .map(|(outcome, _)| outcome.at_ns)
        .collect();
    assert_eq!(times, [5, 7, 9, 1_000]);
}

/// A key that closes the chain leaves the keys after it to the shell, and
/// none reaches the closed chain.
#[test]
fn keys_after_the_key_that_closes_a_chain_reach_the_shell() {
    let (slot, _) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let mut pointer = MemoryInput::new(&open_menu(slot));
    let mut program = Program::new();
    desk.wake(&mut pointer, &mut keyboard(&[]), &mut program)
        .expect("in-memory sources do not fault");
    assert!(desk.menu.is_open());
    program.routed.clear();

    let mut keys = keyboard(&[named_key(NamedKeyCode::Escape), char_key('a')]);
    let woke = desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program);

    assert_eq!(woke, Ok(SeatWake::Served { carried: false }));
    assert!(!desk.menu.is_open(), "Escape closed the chain");
    assert_eq!(queued_keys(&keys), 0);
    assert_eq!(program.routed.len(), 1, "{:?}", program.routed);
    assert_eq!(program.routed[0].1, Some(char_key('a')));
}

/// A clipboard chord under a chain's open quick-entry field reaches the field
/// through the desktop clipboard rather than typing its letter or leaving the
/// chain.
#[test]
fn a_clipboard_chord_reaches_a_chains_open_entry_field() {
    use crate::clipboard::TextClipboard;
    use crate::tests::renaming_menu;

    let mut desk = Desk::new(bar_desktop());
    let geom_theme = desk.shell.session().floating_theme().clone();
    let geom = crate::menu::ChainGeometry {
        screen: desk.comp.screen_rect(),
        scale: desk.comp.scale(),
        theme: &geom_theme,
        epoch: desk.comp.chrome_epoch(),
    };
    desk.menu
        .open(
            ChainOwner::App {
                client: MENU_CLIENT,
                owner: MenuOwner::Window(1),
                open_id: 7,
                revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
            },
            renaming_menu(),
            crate::windows::window_menu_placement(tairix_geometry::Rect::new(100, 100, 0, 0)),
            &geom,
        )
        .expect("the model opens");
    let row = desk.menu.row_rect(0, 0, &geom).expect("the rename row");
    let at = Point::new(
        row.left() + i32::try_from(row.width / 2).expect("fits"),
        row.top() + i32::try_from(row.height / 2).expect("fits"),
    );
    desk.menu
        .handle(&InputEvent::PointerMoved { to: at }, at, &geom, 0);
    let copy = KeyInput::Pressed {
        key: Some(KeyValue::Char('c')),
        modifiers: AbiModifiers {
            ctrl: true,
            ..AbiModifiers::default()
        },
        physical: PhysicalKey::from_usage(0x06).expect("the C key"),
    };
    let mut program = Program::new();
    desk.wake(
        &mut MemoryInput::new(&[]),
        &mut keyboard(&[copy]),
        &mut program,
    )
    .expect("in-memory sources do not fault");
    assert_eq!(desk.clipboard.text(), Some("report"), "the stem was copied");
    assert!(desk.menu.is_open(), "and the chain is still up");
}

/// Which of the bar's hover surfaces are on screen: the window picker, the
/// network readout, the capsule's readout.
fn hover_surfaces(shell: &DesktopShell) -> [bool; 3] {
    let shown = shell.presenter();
    [
        shown.picker_window().is_some(),
        shown.network_window().is_some(),
        shown.readout_window().is_some(),
    ]
}

/// A desktop whose bar has each kind of hover surface to show, and where the
/// pointer rests to open them: an application's slot with two windows, the
/// network signal, the capsule.
fn hovering_desk() -> (Desk, [Point; 3]) {
    let (mut shell, mut comp) = bar_desktop();
    for at in [60, 90] {
        shell
            .open_window(
                &mut comp,
                Point::new(at, at),
                tairix_wm::Surface::new(40, 30).expect("a surface"),
                "Window",
            )
            .expect("a task id is free");
    }
    let windows: Vec<_> = shell
        .session()
        .taskbar()
        .tasks()
        .entries()
        .iter()
        .map(|task| task.id)
        .collect();
    let slot = shell.session().taskbar().apps().get(0).expect("listed");
    let with_windows = slot.clone().with_windows(windows);
    shell.set_apps(&mut comp, vec![with_windows]);
    shell.set_network_report(&mut comp, Some(connected_network()));
    let layout = shell
        .session()
        .taskbar()
        .layout(tairix_geometry::Scale::ONE);
    let points = [
        layout.apps[0].center(),
        layout.notifications[0].center(),
        layout.switchboard.center(),
    ];
    (Desk::new((shell, comp)), points)
}

/// A menu hangs from the same control as what the pointer resting there
/// opened, so the hover surface goes as the menu opens — with no further
/// event — and neither a hand that is not quite still, nor the desktop
/// bringing its screen up to date, puts it back beside the menu.
#[test]
fn a_menu_takes_down_the_hover_surface_of_the_control_it_hangs_from() {
    for hovered in 0..3 {
        let (mut desk, points) = hovering_desk();
        let at = points[hovered];
        let mut program = Program::new();
        let mut wake = |desk: &mut Desk, events: &[InputEvent]| {
            desk.wake(
                &mut MemoryInput::new(events),
                &mut keyboard(&[]),
                &mut program,
            )
            .expect("in-memory sources do not fault");
        };
        wake(&mut desk, &[moved(at.x, at.y)]);
        desk.shell
            .tick_taskbar(&mut desk.comp, tairix_taskbar::PICKER_OPEN_DELAY_NS);
        let mut only = [false; 3];
        only[hovered] = true;
        assert_eq!(hover_surfaces(&desk.shell), only, "the hover opened it");

        wake(&mut desk, &[SECONDARY_PRESS]);
        assert!(desk.menu.is_open(), "control {hovered} has a menu");
        assert_eq!(
            hover_surfaces(&desk.shell),
            [false; 3],
            "control {hovered}: still up beside its menu"
        );
        wake(&mut desk, &[SECONDARY_RELEASE, moved(at.x + 1, at.y)]);
        desk.shell.present(&mut desk.comp);
        desk.shell
            .tick_taskbar(&mut desk.comp, 9 * tairix_taskbar::PICKER_OPEN_DELAY_NS);
        assert!(desk.menu.is_open());
        assert_eq!(
            hover_surfaces(&desk.shell),
            [false; 3],
            "control {hovered}: came back beside its menu"
        );
    }
}

/// The bar is not reachable through a menu: nothing on it lights under a
/// pointer crossing it, and the first motion once the menu has gone does.
#[test]
fn the_bar_lights_nothing_under_a_menu_and_again_once_it_has_gone() {
    let (mut desk, [slot, network, _]) = hovering_desk();
    let mut program = Program::new();
    let mut wake = |desk: &mut Desk, events: &[InputEvent], keys: &[KeyInput]| {
        desk.wake(
            &mut MemoryInput::new(events),
            &mut keyboard(keys),
            &mut program,
        )
        .expect("in-memory sources do not fault");
        desk.shell.session().taskbar().apps().hover()
    };
    assert_eq!(wake(&mut desk, &[moved(slot.x, slot.y)], &[]), Some(0));
    assert_eq!(wake(&mut desk, &open_menu(network), &[]), None);
    assert!(desk.menu.is_open());
    assert_eq!(wake(&mut desk, &[moved(slot.x, slot.y)], &[]), None);
    assert_eq!(
        wake(&mut desk, &[], &[named_key(NamedKeyCode::Escape)]),
        None
    );
    assert!(!desk.menu.is_open());
    assert_eq!(wake(&mut desk, &[moved(slot.x + 1, slot.y)], &[]), Some(0));
}

/// A desktop whose open menu was lent a window as its first row's child: the
/// window, and where it hangs.
fn lent_desk() -> (Desk, tairix_wm::WindowId, tairix_geometry::Rect) {
    let mut desk = Desk::new((shell(), compositor()));
    let lent = desk
        .shell
        .open_window(
            &mut desk.comp,
            Point::new(500, 200),
            tairix_wm::Surface::new(120, 80).expect("a surface"),
            "Info",
        )
        .expect("a task id is free");
    let theme = desk.shell.session().floating_theme().clone();
    let geom = chain_geometry_over(&desk.comp, &theme);
    let anchor = tairix_geometry::Rect::new(100, 100, 0, 0);
    desk.menu
        .open(
            APP,
            guest_model(),
            tairix_controls::PlatePlacement::adjacent(anchor),
            &geom,
        )
        .expect("the model opens");
    let row = desk.menu.row_rect(0, 0, &geom).expect("its row").center();
    let _ = desk.menu.handle(&moved(row.x, row.y), row, &geom, 0);
    let _ = desk.menu.take_answers();
    desk.menu
        .give_window(
            &APP,
            AppMenuItemId::new(1).expect("non-zero"),
            (55, (120, 80)),
            &geom,
        )
        .expect("the row wants its child");
    let (_, rect) = desk.menu.lent_window().expect("lent");
    assert!(desk
        .shell
        .present_menu_chain(&mut desk.comp, &mut desk.menu, None));
    desk.shell
        .lend_to_chain(&mut desk.comp, Some((lent, rect.origin)));
    (desk, lent, rect)
}

/// The releases `window` was routed.
fn releases_of(program: &Program, window: tairix_wm::WindowId) -> usize {
    program
        .outcomes()
        .into_iter()
        .filter(|outcome| {
            matches!(
                outcome,
                ShellOutcome::WindowManager(InputResponse::ClientPointerReleased {
                    window: to,
                    ..
                }) if *to == window
            )
        })
        .count()
}

/// A click in a window lent to a menu as a row's child is that window's,
/// press and release alike, however many wakes apart they arrive.
#[test]
fn a_click_in_a_lent_window_survives_the_wake_between_its_press_and_release() {
    let (mut desk, lent, rect) = lent_desk();
    let mut program = Program::new();
    let at = rect.center();
    for events in [
        &[moved(at.x, at.y)][..],
        &[PRIMARY_PRESS],
        &[moved(at.x + 1, at.y)],
        &[PRIMARY_RELEASE],
    ] {
        desk.wake(
            &mut MemoryInput::new(events),
            &mut keyboard(&[]),
            &mut program,
        )
        .expect("in-memory sources do not fault");
    }
    assert_eq!(releases_of(&program, lent), 1, "{:?}", program.outcomes());
    assert_eq!(
        desk.shell.take_abandoned(),
        tairix_wm::Abandoned::default(),
        "no press was taken from it, nor was it ever left"
    );
    assert!(desk.menu.is_open());
}

/// A press held in a lent window keeps the pointer until it comes up, so a
/// slider dragged there and let go over the menu chooses no row of it; the
/// pointer then back on the menu has left the window, which is told.
#[test]
fn a_press_held_in_a_lent_window_is_not_let_go_on_the_menu() {
    let (mut desk, lent, rect) = lent_desk();
    let mut program = Program::new();
    let theme = desk.shell.session().floating_theme().clone();
    let quit = desk
        .menu
        .row_rect(0, 1, &chain_geometry_over(&desk.comp, &theme))
        .expect("its row")
        .center();
    let at = rect.center();
    for events in [
        &[moved(at.x, at.y), PRIMARY_PRESS][..],
        &[moved(quit.x, quit.y)],
        &[PRIMARY_RELEASE],
    ] {
        desk.wake(
            &mut MemoryInput::new(events),
            &mut keyboard(&[]),
            &mut program,
        )
        .expect("in-memory sources do not fault");
    }
    assert_eq!(releases_of(&program, lent), 1, "{:?}", program.outcomes());
    assert!(desk.menu.is_open(), "no row was chosen");
    assert_eq!(desk.menu.lent_window().map(|(id, _)| id), Some(55));

    let _ = desk.shell.take_abandoned();
    for to in [at, quit] {
        desk.wake(
            &mut MemoryInput::new(&[moved(to.x, to.y)]),
            &mut keyboard(&[]),
            &mut program,
        )
        .expect("in-memory sources do not fault");
    }
    assert_eq!(
        desk.shell.take_abandoned().left.map(|(window, _)| window),
        Some(lent)
    );
}

/// A lent window put out of sight under a press held in it is told that the
/// press is over: the release that would have ended it is no longer its.
#[test]
fn a_lent_window_let_go_of_under_a_press_is_told_the_press_is_over() {
    let (mut desk, lent, rect) = lent_desk();
    let at = rect.center();
    desk.wake(
        &mut MemoryInput::new(&[moved(at.x, at.y), PRIMARY_PRESS]),
        &mut keyboard(&[]),
        &mut Program::new(),
    )
    .expect("in-memory sources do not fault");
    assert_eq!(desk.shell.router().pressed_in(), Some(lent));
    desk.shell.lend_to_chain(&mut desk.comp, None);
    assert_eq!(desk.shell.router().pressed_in(), None);
    assert_eq!(
        desk.shell.take_abandoned().client.map(|(window, _)| window),
        Some(lent)
    );
}

/// A modifier edge reaches the seat's modifier state whoever holds the seat,
/// so a click after the grab is not stamped with a modifier already released.
#[test]
fn a_modifier_edge_under_a_chain_reaches_the_seat() {
    let (slot, _) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let mut program = Program::new();
    desk.wake(
        &mut MemoryInput::new(&open_menu(slot)),
        &mut keyboard(&[]),
        &mut program,
    )
    .expect("in-memory sources do not fault");
    assert!(desk.menu.is_open());

    let mut keys = keyboard(&[shift_held(true)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");

    assert!(
        desk.menu.is_open(),
        "a modifier edge is not a key to the chain"
    );
    assert!(desk.shell.modifiers().shift);
}

#[test]
fn a_modifier_edge_under_the_lock_reaches_the_seat() {
    let mut desk = Desk::new((shell(), compositor()));
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));

    drain_locked(
        &mut desk.seat(),
        &mut MemoryInput::new(&[]),
        &mut keyboard(&[shift_held(true)]),
        &mut ScriptedUnlocker::refusing(),
        0,
    )
    .expect("in-memory sources do not fault");

    assert!(desk.lock.is_locked());
    assert!(desk.shell.modifiers().shift);
}

#[test]
fn a_modifier_edge_behind_the_screensaver_reaches_the_seat() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[shift_held(true), char_key('a')]);

    let waking = drain_away(&mut desk.seat(), &mut MemoryInput::new(&[]), &mut keys, 0)
        .expect("in-memory sources do not fault");

    assert!(desk.shell.modifiers().shift);
    assert_eq!(queued_keys(&keys), 0, "the waking key reaches nothing");
    assert_eq!(waking, Waking::Acted, "a key is a deliberate gesture");
}

/// Motion alone is what a preview may hold through; a press or a scroll is
/// never mistaken for it.
#[test]
fn a_drain_behind_the_screensaver_tells_motion_from_a_deliberate_gesture() {
    let mut desk = Desk::new((shell(), compositor()));
    let drained = |desk: &mut Desk, events: &[InputEvent]| {
        drain_away(
            &mut desk.seat(),
            &mut MemoryInput::new(events),
            &mut keyboard(&[]),
            0,
        )
        .expect("in-memory sources do not fault")
    };
    assert_eq!(
        drained(&mut desk, &[moved(10, 10), moved(12, 11)]),
        Waking::Moved
    );
    assert_eq!(
        drained(
            &mut desk,
            &[
                moved(10, 10),
                InputEvent::PointerPressed {
                    button: tairix_wm::PointerButton::Primary
                }
            ]
        ),
        Waking::Acted
    );
    assert_eq!(
        drained(&mut desk, &[InputEvent::PointerScrolled { dx: 0, dy: 3 }]),
        Waking::Acted
    );
    assert_eq!(
        drained(&mut desk, &[]),
        Waking::Moved,
        "nothing drained is no gesture"
    );
}

/// The device keeps moving while the screensaver has the stream: the seat
/// follows it, so the first press after the screensaver goes is hit-tested
/// where the pointer is, not where it was when the screensaver started.
#[test]
fn the_pointer_follows_the_device_behind_the_screensaver() {
    let mut desk = Desk::new((shell(), compositor()));
    desk.shell.refresh_cursor(&mut desk.comp);
    drain_away(
        &mut desk.seat(),
        &mut MemoryInput::new(&[moved(300, 200), moved(610, 420)]),
        &mut keyboard(&[]),
        0,
    )
    .expect("in-memory sources do not fault");
    assert_eq!(desk.shell.router().pointer(), Point::new(610, 420));
    let cursor = desk.comp.cursor_bounds().expect("the pointer is installed");
    assert!(cursor.contains(Point::new(610, 420)));
}

/// The same holds at the lock, for the motion it is given before the unlock.
#[test]
fn the_pointer_follows_the_device_at_the_lock() {
    let mut desk = Desk::new((shell(), compositor()));
    desk.shell.refresh_cursor(&mut desk.comp);
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    drain_locked(
        &mut desk.seat(),
        &mut MemoryInput::new(&[moved(250, 140)]),
        &mut keyboard(&[]),
        &mut ScriptedUnlocker::refusing(),
        0,
    )
    .expect("in-memory sources do not fault");
    assert!(desk.lock.is_locked());
    assert_eq!(desk.shell.router().pointer(), Point::new(250, 140));
}

/// Losing the seat part-way through any drain is reported as losing the
/// seat, not as a generic input fault.
#[test]
fn every_drain_reports_the_fault_its_channel_raised() {
    let mut desk = Desk::new((shell(), compositor()));
    let revoked = || MemoryInput::faulting(&[moved(10, 10)], Errno::SeatRevoked);

    assert_eq!(
        desk.wake(&mut revoked(), &mut keyboard(&[]), &mut Program::new()),
        Err(Errno::SeatRevoked)
    );
    assert_eq!(
        drain_away(&mut desk.seat(), &mut revoked(), &mut keyboard(&[]), 0),
        Err(Errno::SeatRevoked)
    );
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    assert_eq!(
        drain_locked(
            &mut desk.seat(),
            &mut revoked(),
            &mut keyboard(&[]),
            &mut ScriptedUnlocker::refusing(),
            0,
        ),
        Err(Errno::SeatRevoked)
    );
}

/// A keyboard fault is reported the same way, from the lock's drain and from
/// the shell's own.
#[test]
fn a_keyboard_fault_is_reported_as_raised() {
    let faulting = || {
        KeyboardInputSource::new(
            Keys {
                records: VecDeque::new(),
                fault: Some(Errno::SeatNotOwner),
            },
            NO_REPEAT,
        )
    };
    let mut desk = Desk::new((shell(), compositor()));
    assert_eq!(
        desk.wake(
            &mut MemoryInput::new(&[]),
            &mut faulting(),
            &mut Program::new()
        ),
        Err(Errno::SeatNotOwner)
    );
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    assert_eq!(
        drain_locked(
            &mut desk.seat(),
            &mut MemoryInput::new(&[]),
            &mut faulting(),
            &mut ScriptedUnlocker::refusing(),
            0,
        ),
        Err(Errno::SeatNotOwner)
    );
}

/// A chain's drain reports the fault too.
#[test]
fn a_chain_drain_reports_the_fault_its_channel_raised() {
    let (slot, _) = slot_and_row();
    let mut desk = Desk::new(bar_desktop());
    let mut program = Program::new();
    desk.wake(
        &mut MemoryInput::new(&open_menu(slot)),
        &mut keyboard(&[]),
        &mut program,
    )
    .expect("in-memory sources do not fault");
    assert!(desk.menu.is_open());

    let mut faulting = MemoryInput::faulting(&[], Errno::SeatNotOwner);
    assert_eq!(
        desk.wake(&mut faulting, &mut keyboard(&[]), &mut program),
        Err(Errno::SeatNotOwner)
    );
}

#[test]
fn a_logout_ends_the_wake_at_once() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[char_key('q'), char_key('x')]);
    let mut program = Program::new();
    program.decide = |_| Routed::EndSession;

    let woke = desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program);

    assert_eq!(woke, Ok(SeatWake::EndSession));
    assert_eq!(queued_keys(&keys), 1, "nothing after the logout is applied");
}

#[test]
fn stepping_aside_applies_nothing_after_it() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[char_key('s'), char_key('x')]);
    let mut program = Program::new();
    program.decide = |_| Routed::SwitchUser;
    program.switch_accepted = true;

    let woke = desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program);

    assert_eq!(woke, Ok(SeatWake::SteppedAside));
    assert_eq!(program.routed.len(), 1);
    assert_eq!(queued_keys(&keys), 1);
}

#[test]
fn a_refused_switch_keeps_serving() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[char_key('s'), char_key('x')]);
    let mut program = Program::new();
    program.decide = |_| Routed::SwitchUser;

    let woke = desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program);

    assert_eq!(woke, Ok(SeatWake::Served { carried: false }));
    assert_eq!(program.routed.len(), 2);
    assert_eq!(queued_keys(&keys), 0);
}

/// The security property of the lock coming down: whatever is queued when
/// the broker's answer lands was typed or moved at the locked screen, so it
/// is spent on the lock — which takes nothing while it checks — and none of
/// it reaches the desktop the unlock uncovers.
#[test]
fn everything_queued_when_the_unlock_lands_is_spent_on_the_lock() {
    let mut desk = Desk::new((shell(), compositor()));
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    let mut unlocker = broker(&[Verdict::Verified]);
    drain_locked(
        &mut desk.seat(),
        &mut MemoryInput::new(&[]),
        &mut keyboard(&typed_password("hunter2")),
        &mut unlocker,
        0,
    )
    .expect("in-memory sources do not fault");
    assert!(desk.lock.is_locked(), "asked, not yet answered");

    // Were this tail routed on, its Enter would offer "s" as a password.
    let mut keys = keyboard(&[char_key('s'), named_key(NamedKeyCode::Enter)]);
    let outcome = adopt_unlocks(
        &mut desk.seat(),
        (&mut MemoryInput::new(&[PRIMARY_PRESS]), &mut keys),
        &mut unlocker,
        0,
    )
    .expect("in-memory sources do not fault");

    assert_eq!(outcome, LockOutcome::Unlocked);
    assert!(!desk.lock.is_locked());
    assert_eq!(queued_keys(&keys), 0, "the tail was drained into the lock");
    assert_eq!(unlocker.courier().offered, vec![String::from("hunter2")]);
    assert_eq!(desk.comp.window_count(), 0, "the tail reached nothing");
}

/// A refusal leaves the lock up, still asking.
#[test]
fn a_refused_unlock_keeps_the_screen_locked() {
    let mut desk = Desk::new((shell(), compositor()));
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    let mut unlocker = broker(&[Verdict::Refused]);
    drain_locked(
        &mut desk.seat(),
        &mut MemoryInput::new(&[]),
        &mut keyboard(&typed_password("wrong")),
        &mut unlocker,
        0,
    )
    .expect("in-memory sources do not fault");

    let outcome = adopt_unlocks(
        &mut desk.seat(),
        (&mut MemoryInput::new(&[]), &mut keyboard(&[])),
        &mut unlocker,
        0,
    )
    .expect("in-memory sources do not fault");

    assert_eq!(outcome, LockOutcome::Pending);
    assert!(desk.lock.is_locked());
}

/// Ctrl+Alt+Delete pressed.
fn secure_attention() -> KeyInput {
    KeyInput::Pressed {
        key: Some(KeyValue::Named(NamedKeyCode::Delete)),
        modifiers: AbiModifiers {
            ctrl: true,
            alt: true,
            ..AbiModifiers::default()
        },
        physical: PhysicalKey::from_usage(0x4C).expect("the Delete key"),
    }
}

#[test]
fn the_secure_attention_key_reaches_the_session_and_never_the_shell() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut keys = keyboard(&[char_key('a'), secure_attention(), char_key('b')]);
    let mut program = Program::new();

    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");

    assert_eq!(program.attended, 1);
    assert_eq!(program.routed.len(), 1, "only the key before it was routed");
    assert_eq!(program.routed[0].1, Some(char_key('a')));
    assert_eq!(
        queued_keys(&keys),
        1,
        "what follows is for whatever it brought up"
    );
}

/// A stand-in broker for the prompt: it records each question and answers
/// none, so what reaches it is all a test needs to see.
#[derive(Default)]
struct Asked {
    listings: usize,
    offers: Vec<String>,
    tickets: tairix_greeter::Tickets,
}

impl Elevator for Asked {
    fn authorisers(&mut self, _program: &str) -> Ticket {
        self.listings += 1;
        self.tickets.issue()
    }

    fn offer(&mut self, _username: &str, password: &str, _request: &AuthoriseRequest) -> Ticket {
        self.offers.push(String::from(password));
        self.tickets.issue()
    }
}

#[test]
fn while_the_prompt_is_up_every_key_is_its_and_the_attention_key_answers_on_it() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut prompt = AuthorisePrompt::new();
    let mut asked = Asked::default();
    let request = AuthoriseRequest {
        program: String::from(tairix_abi::DATETIME_RUN_PATH),
        elevation: Elevation::Launch,
        requester: String::from("Date & Time"),
        bundle: None,
        purpose: String::from("wants to change the date and time."),
        asker: None,
    };
    assert!(prompt.ask(request, &mut asked, &desk.shell, &mut desk.comp));
    let mut keys = keyboard(&[secure_attention(), char_key('p')]);

    let outcome = drain_authorising(
        &mut desk.seat(),
        (&mut MemoryInput::new(&[]), &mut keys),
        &mut prompt,
        &mut asked,
        0,
    )
    .expect("in-memory sources do not fault");

    assert_eq!(outcome, PromptOutcome::Pending);
    assert_eq!(queued_keys(&keys), 0, "every key was the prompt's");
    assert!(
        asked.offers.is_empty(),
        "nothing is offered before the listing lands"
    );
    assert!(prompt.is_up());
}

fn capture_chord(physical: PhysicalKey) -> KeyInput {
    KeyInput::Pressed {
        key: Some(KeyValue::Char('#')),
        modifiers: AbiModifiers {
            shift: true,
            meta: true,
            ..AbiModifiers::default()
        },
        physical,
    }
}

#[test]
fn a_capture_chord_reaches_the_capture_before_the_shell_and_escape_ends_it() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut program = Program::new();
    let mut keys = keyboard(&[capture_chord(PhysicalKey::DIGIT_5)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    assert_eq!(desk.capture.holding_name(), "bar");
    assert!(program.routed.is_empty(), "the shell never saw the chord");
    let mut keys = keyboard(&[named_key(NamedKeyCode::Escape), char_key('x')]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    assert_eq!(desk.capture.holding_name(), "idle");
    assert_eq!(queued_keys(&keys), 0);
    assert_eq!(
        program.routed.len(),
        1,
        "what follows reaches the shell, as after a chain it closes"
    );
    assert_eq!(program.routed[0].1, Some(char_key('x')));
}

#[test]
fn a_chord_while_the_capture_menu_is_open_ends_the_menu_and_the_bar() {
    let mut desk = Desk::new((shell(), compositor()));
    let mut program = Program::new();
    let mut keys = keyboard(&[capture_chord(PhysicalKey::DIGIT_5)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    let at = desk
        .capture
        .bar_part_centre(BarPart::Options, &desk.comp)
        .expect("the bar is up");
    let mut pointer = MemoryInput::new(&[moved(at.x, at.y), PRIMARY_PRESS, PRIMARY_RELEASE]);
    desk.wake(&mut pointer, &mut keyboard(&[]), &mut program)
        .expect("in-memory sources do not fault");
    assert!(desk.menu.is_open(), "the Options menu is the seat's chain");
    let mut keys = keyboard(&[capture_chord(PhysicalKey::DIGIT_3)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    assert!(!desk.menu.is_open());
    assert_eq!(
        desk.capture.holding_name(),
        "idle",
        "the chord cancelled the bar"
    );
    assert!(desk.capture.take_work().is_empty());
}

#[test]
fn no_capture_chord_is_taken_while_the_screen_is_locked() {
    let mut desk = Desk::new((shell(), compositor()));
    assert!(desk
        .lock
        .engage(("ann", "ann"), &desk.shell, &mut desk.comp));
    let mut program = Program::new();
    let mut keys = keyboard(&[capture_chord(PhysicalKey::DIGIT_3)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    assert!(desk.capture.take_work().is_empty());
    assert_eq!(queued_keys(&keys), 1, "the key stays the lock's");
}

#[test]
fn a_screen_chord_is_a_still_and_a_press_rings_only_while_clicks_are_shown() {
    use tairix_abi::driver::display::RefreshRate;

    let mut desk = Desk::new((shell(), compositor()));
    let mut program = Program::new();
    let mut keys = keyboard(&[capture_chord(PhysicalKey::DIGIT_3)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("in-memory sources do not fault");
    assert!(desk
        .capture
        .take_work()
        .iter()
        .any(|work| matches!(work, CaptureWork::Still(_))));
    let rung = |desk: &Desk| {
        desk.shell
            .pointer_aids_park_deadline_ns(0, u64::MAX, RefreshRate::ASSUMED)
            < u64::MAX
    };
    let mut press = MemoryInput::new(&[moved(5, 5), PRIMARY_PRESS, PRIMARY_RELEASE]);
    desk.wake(&mut press, &mut keyboard(&[]), &mut program)
        .expect("in-memory sources do not fault");
    assert!(!rung(&desk), "no recording shows clicks");
    desk.capture.ring_clicks(true);
    let mut press = MemoryInput::new(&[PRIMARY_PRESS, PRIMARY_RELEASE]);
    desk.wake(&mut press, &mut keyboard(&[]), &mut program)
        .expect("in-memory sources do not fault");
    assert!(rung(&desk), "the press rings the pointer");
}

/// A window reading the keyboard raw is routed every key, one that typed
/// nothing among them, with the record it came from.
#[test]
fn a_raw_window_is_routed_every_key() {
    let mut desk = Desk::new((shell(), compositor()));
    let window = opaque_window(&mut desk.comp, Point::new(200, 200), 300, 300);
    let mut program = Program::new();
    let focus = [moved(250, 250), PRIMARY_PRESS, PRIMARY_RELEASE];
    desk.wake(
        &mut MemoryInput::new(&focus),
        &mut keyboard(&[]),
        &mut program,
    )
    .expect("served");
    assert!(desk.comp.set_window_keyboard(window, KeyboardMode::Raw));
    program.routed.clear();
    let mut keys = keyboard(&[shift_held(true), char_key('a'), shift_held(false)]);
    desk.wake(&mut MemoryInput::new(&[]), &mut keys, &mut program)
        .expect("served");
    let routed: Vec<_> = program
        .routed
        .iter()
        .map(|(outcome, record)| (&outcome.value, *record))
        .collect();
    assert_eq!(routed.len(), 3);
    assert_eq!(
        routed[0],
        (
            &ShellOutcome::WindowManager(InputResponse::UntypedKey { window }),
            Some(shift_held(true))
        )
    );
    assert!(matches!(
        routed[1].0,
        ShellOutcome::WindowManager(InputResponse::Key { window: to, .. }) if *to == window
    ));
    assert_eq!(
        routed[2],
        (
            &ShellOutcome::WindowManager(InputResponse::UntypedKey { window }),
            Some(shift_held(false))
        )
    );
}

/// The pointer locked to a window is drained as its device's displacement and
/// routed to that window; a holder that takes the pointer ends the lock, and
/// the device's motion moves the pointer again.
#[test]
fn a_locked_pointer_drains_to_its_window_until_another_holder_takes_it() {
    let mut desk = Desk::new((shell(), compositor()));
    let window = opaque_window(&mut desk.comp, Point::new(200, 200), 300, 300);
    let mut program = Program::new();
    let focus = [moved(250, 250), PRIMARY_PRESS, PRIMARY_RELEASE];
    desk.wake(
        &mut MemoryInput::new(&focus),
        &mut keyboard(&[]),
        &mut program,
    )
    .expect("served");
    assert_eq!(desk.shell.lock_pointer(window, &mut desk.comp), Ok(()));
    program.routed.clear();
    let motion = [
        InputEvent::PointerMotion { dx: 3, dy: 4 },
        InputEvent::PointerMotion { dx: -1, dy: 2 },
    ];
    let mut pointer = MemoryInput::new(&motion);
    desk.wake(&mut pointer, &mut keyboard(&[]), &mut program)
        .expect("served");
    assert!(pointer.locked, "the drain read it locked");
    assert_eq!(
        program.outcomes(),
        [&ShellOutcome::WindowManager(InputResponse::LockedMotion {
            window,
            dx: 2,
            dy: 6
        })],
        "one batch of motion, summed"
    );

    let _ =
        drain_away(&mut desk.seat(), &mut pointer, &mut keyboard(&[]), 0).expect("a sound stream");
    assert!(!pointer.locked);
    assert_eq!(desk.shell.pointer_lock(), None);
    assert_eq!(
        desk.shell.take_lock_news(&mut desk.comp),
        Some((window, true))
    );
    assert_eq!(
        desk.shell.take_lock_news(&mut desk.comp),
        Some((window, false))
    );
    assert_eq!(desk.shell.take_lock_news(&mut desk.comp), None);
}
