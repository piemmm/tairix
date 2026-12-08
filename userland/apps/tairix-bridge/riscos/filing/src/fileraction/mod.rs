//! `Filer_Action` (`plans/RISCOS-EMULATOR.md` §9.2): the task `*Filer_Action`
//! starts, which takes the selection and the operation `FilerSWIs` sends it
//! and works through them in the session, a step between polls, its window
//! showing where the work has got to. A quick operation shows no window;
//! one that goes on shows it after a second, at once where it is verbose or
//! asks before each object, and an error, a question or a find always. At
//! the end the window stays where the operation counted, was verbose or
//! left locked objects, until it is answered; otherwise the task ends.
//!
//! Its code is the host's: what it calls that may wait, `Wimp_Initialise`
//! and `Wimp_Poll`, it calls through a stub in its module, which comes back
//! to it once the call has returned.

mod job;
pub(crate) mod message;
mod window;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;

use tairix_riscos_arm::instruction::{CallOp, Op};
use tairix_riscos_arm::psr;
use tairix_riscos_kernel::desktop::message::HEADER;
use tairix_riscos_kernel::desktop::wimp::{reason, TASK};
use tairix_riscos_kernel::error::Error;
use tairix_riscos_kernel::filing::filetype::TEXT;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::MemoryError;
use tairix_riscos_kernel::module::{instruction, routine_branch, Builtin, Command, Resource};
use tairix_riscos_kernel::msgtrans::{Own, OwnFile};
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs, World};
use tairix_riscos_kernel::swi::os::{self as swi};
use tairix_riscos_kernel::swi::{wimp, X};

use job::{option, Answer, Counts, Job, Operation, State};
use window::{Shown, View};

const MESSAGES: &[u8] = include_bytes!("../../resources/FilerAct/Messages");
const MESSAGES_FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.FilerAct.Messages\0");

/// A copy or move whose destination is its source or lies within it.
const INTO_ITSELF: Error = Error {
    number: 0,
    token: "IntoItself",
};

/// A filing system answering a read with more than it was asked for.
const MISREAD: Error = Error {
    number: 0,
    token: "Misread",
};

/// The messages the task takes, besides `Message_Quit`.
const TAKES: [u32; 3] = [
    message::SELECTION_DIRECTORY,
    message::ADD_SELECTION,
    message::ACTION,
];
const QUIT: u32 = 0;
const WIMP_VERSION: u32 = 310;
/// How long the work goes on unseen, in centiseconds.
const UNSEEN_MOST: u32 = 100;
/// The least time between the window's updates while the work runs, in
/// centiseconds: a screen's frame, the soonest it can show one.
const UPDATE_EVERY: u32 = 2;
/// The most objects a selection holds: a containment bound on what one
/// client can have the task keep.
const LEAVES_MOST: usize = 1 << 16;
/// Where the reasons that are not wanted lie in a poll's mask.
const NO_NULLS: u32 = 1 << reason::NULL;
const NO_POINTER: u32 = (1 << reason::POINTER_LEAVING) | (1 << reason::POINTER_ENTERING);
/// `OS_ConvertVariform`'s kind that punctuates a number as the territory
/// does.
const PUNCTUATED: u32 = 6;
const ABEX: u32 = u32::from_le_bytes(*b"ABEX");

/// `Filer_Action`.
pub static FILER_ACTION: Builtin = Builtin {
    title: "Filer_Action",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[Command::new(
        "Filer_Action",
        (0, 0),
        "*Filer_Action starts a task that copies, moves, deletes, counts or searches through the objects a task then hands it with the FilerAction SWIs, its window showing how far it has got.",
        Some("Syntax: *Filer_Action"),
        command,
    )],
    init: Some(init),
    finalise: Some(finalise),
    start: Some(start),
    routines: &[returned],
    leaves_frames: false,
    vectors: &[],
    resources: &[Resource {
        name: "Resources.FilerAct.Messages",
        file_type: TEXT,
        data: MESSAGES,
    }],
    code: Some(emit),
};

/// The routine the stub comes back to.
const RETURNED: usize = 0;

/// The stub: the SWI R12 names, then back to [`returned`].
fn emit(first: i32) -> Result<Vec<u32>, MemoryError> {
    let mut words = Vec::new();
    words.try_reserve_exact(2)?;
    words.push(instruction(Op::Call {
        op: CallOp::Swi,
        value: X | swi::CALL_A_SWI_R12,
    })?);
    words.push(routine_branch(1, first, RETURNED)?);
    Ok(words)
}

/// The module's messages, opened while it is active.
struct Messages {
    own: Own,
    workspace: u32,
}

fn own(world: &mut World) -> Option<&mut Own> {
    world
        .extension::<Messages>()
        .map(|messages| &mut messages.own)
}

fn init(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let workspace = os.rma_claim(MESSAGES_FILE.room())?;
    let held = MESSAGES_FILE
        .place(os, workspace)
        .and_then(|own| os.hold_extension(Messages { own, workspace }));
    if let Err(failure) = held {
        os.rma_free(workspace)?;
        return Err(failure);
    }
    Ok(())
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.close_own(own)?;
    let workspace = os
        .extension::<Messages>()
        .map(|messages| messages.workspace);
    os.release_extension::<Messages>();
    match workspace {
        Some(workspace) => os.rma_free(workspace),
        None => Ok(()),
    }
}

/// `*Filer_Action`: the module entered as the application.
fn command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = regs.r[0];
    os.with_text(FILER_ACTION.title.as_bytes(), 0, |os, title| {
        let mut enter = Regs::default();
        enter.r[..3].copy_from_slice(&[swi::module::ENTER, title, tail]);
        os.perform(X | swi::MODULE, &mut enter)
    })
}

/// The call the stub is to make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Call {
    Initialise,
    Poll,
}

/// A button of the window, by what it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Answer(Answer),
    Run,
    View,
    Ok,
}

const RUNNING: &[Button] = &[Button::Answer(Answer::Abort)];
const ASKING: &[Button] = &[
    Button::Answer(Answer::Abort),
    Button::Answer(Answer::No),
    Button::Answer(Answer::Yes),
    Button::Answer(Answer::Quiet),
];
const STOPPED: &[Button] = &[
    Button::Answer(Answer::Abort),
    Button::Answer(Answer::Skip),
    Button::Answer(Answer::Retry),
];
const FOUND: &[Button] = &[
    Button::Answer(Answer::Abort),
    Button::Run,
    Button::View,
    Button::Answer(Answer::Continue),
];
const FINISHED: &[Button] = &[Button::Ok];

/// A `Filer_Action` task.
struct Task {
    call: Call,
    handle: u32,
    window: Option<u32>,
    open: bool,
    shown: Shown,
    buttons: &'static [Button],
    directory: Vec<u8>,
    leaves: Vec<Vec<u8>>,
    job: Option<Job>,
    began: u32,
    /// When the window last showed the running work.
    updated: u32,
}

/// The module's start: its slot made what it needs and its blocks laid out,
/// then the task begun.
fn start(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let mut slot = Regs::default();
    slot.r[..2].copy_from_slice(&[window::SLOT_BYTES, u32::MAX]);
    os.perform(X | wimp::SLOT_SIZE, &mut slot)?;
    if slot.r[0] < window::SLOT_BYTES {
        return Err(os.no_memory());
    }
    let name = os.own_text(own, "Name", &[])?;
    window::lay_out(os, &name, &TAKES)?;
    os.hold_context_extension(
        Task {
            call: Call::Initialise,
            handle: 0,
            window: None,
            open: false,
            shown: Shown::default(),
            buttons: &[],
            directory: Vec::new(),
            leaves: Vec::new(),
            job: None,
            began: 0,
            updated: 0,
        },
        ended,
    )?;
    depart(os, Call::Initialise, 0)
}

/// The task's context ended: any file part-copied let go.
fn ended(os: &mut Os<'_>, value: Box<dyn Any>) {
    if let Ok(task) = value.downcast::<Task>() {
        if let Some(mut job) = task.job {
            let _ = job.answer(os, Answer::Abort);
        }
    }
}

/// The buffer the job reads through.
fn buffer() -> (u32, u32) {
    (window::BUFFER, window::BUFFER_BYTES)
}

/// Control on to the stub, to make `call`, polling with `mask`.
fn depart(os: &mut Os<'_>, call: Call, mask: u32) -> Result<(), Fail> {
    if let Some(task) = os.extension::<Task>() {
        task.call = call;
    }
    let mut registers = [0; 15];
    match call {
        Call::Initialise => {
            registers[..4].copy_from_slice(&[WIMP_VERSION, TASK, window::NAME, window::LIST]);
            registers[12] = X | wimp::INITIALISE;
        }
        Call::Poll => {
            registers[..2].copy_from_slice(&[mask, window::POLL]);
            registers[12] = X | wimp::POLL;
        }
    }
    registers[13] = APPLICATION + window::SLOT_BYTES;
    let stub = os
        .guest_code_of(&FILER_ACTION)
        .ok_or_else(|| os.no_memory())?;
    let bits = os.caller_bits();
    Err(os.continue_in_user(bits, stub, registers, 0))
}

/// The stub's call come back: the task begun, or the event it gave dealt
/// with, then the next poll, or the task's end.
fn returned(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let regs = *regs;
    let call = os.extension::<Task>().map(|task| task.call);
    if regs.flag(psr::V) {
        return quit(os, Some(regs.r[0]));
    }
    let going = match call {
        Some(Call::Initialise) => window::create(os).map(|window| {
            if let Some(task) = os.extension::<Task>() {
                task.handle = regs.r[1];
                task.window = Some(window);
            }
            true
        }),
        Some(Call::Poll) => os
            .with_extension(|task: &mut Task, os| task.event(os, regs.r[0]))
            .unwrap_or(Ok(false)),
        None => Ok(false),
    };
    match going {
        Ok(true) => {
            let mask = os.extension::<Task>().map_or(NO_NULLS, |task| task.mask());
            depart(os, Call::Poll, mask)
        }
        Ok(false) => quit(os, None),
        Err(Fail::Error(block)) => quit(os, Some(block)),
        Err(unwind) => Err(unwind),
    }
}

/// The task closed down, and the program ended, by the error at `error`
/// where there is one.
fn quit(os: &mut Os<'_>, error: Option<u32>) -> Result<(), Fail> {
    let handle = os.extension::<Task>().map_or(0, |task| task.handle);
    if let Some(task) = os.release_extension::<Task>() {
        ended(os, Box::new(task));
    }
    let mut close = Regs::default();
    close.r[..2].copy_from_slice(&[handle, TASK]);
    let _ = os.perform(X | wimp::CLOSE_DOWN, &mut close);
    let mut regs = Regs::default();
    if let Some(block) = error {
        regs.r[0] = block;
        return os.perform(swi::GENERATE_ERROR, &mut regs);
    }
    regs.r[..3].copy_from_slice(&[0, ABEX, 0]);
    os.perform(swi::EXIT, &mut regs)
}

/// The monotonic time, in centiseconds.
fn now(os: &mut Os<'_>) -> Result<u32, Fail> {
    let mut regs = Regs::default();
    os.perform(X | swi::READ_MONOTONIC_TIME, &mut regs)?;
    Ok(regs.r[0])
}

/// `value` punctuated as the territory punctuates numbers.
fn number(os: &mut Os<'_>, value: u64) -> Result<Vec<u8>, Fail> {
    os.write_bytes(window::NUMBER, &value.to_le_bytes())?;
    let text = window::NUMBER + 8;
    let mut regs = Regs::default();
    regs.r[..5].copy_from_slice(&[window::NUMBER, text, window::NUMBER_ROOM, 8, PUNCTUATED]);
    os.perform(X | swi::CONVERT_VARIFORM, &mut regs)?;
    let (digits, _) = os.read_until(text, window::NUMBER_ROOM as usize, |b| b == 0)?;
    Ok(digits)
}

impl Task {
    /// The poll's mask: null events only while there is work to do.
    fn mask(&self) -> u32 {
        let working = self
            .job
            .as_ref()
            .is_some_and(|job| job.state == State::Running);
        NO_POINTER | if working { 0 } else { NO_NULLS }
    }

    /// The event `reason` the poll gave dealt with: whether the task goes on.
    fn event(&mut self, os: &mut Os<'_>, reason: u32) -> Result<bool, Fail> {
        match reason {
            reason::NULL => self.work(os),
            reason::OPEN_WINDOW_REQUEST => window::reopen(os).map(|()| true),
            reason::CLOSE_WINDOW_REQUEST => self.answer(os, Answer::Abort),
            reason::MOUSE_CLICK => self.click(os),
            reason::USER_MESSAGE | reason::USER_MESSAGE_RECORDED => self.message(os),
            _ => Ok(true),
        }
    }

    /// A message: the selection, the operation, or the end.
    fn message(&mut self, os: &mut Os<'_>) -> Result<bool, Fail> {
        let size = os.read_word(window::POLL)?;
        let carried = |offset: usize| window::POLL + len32(offset);
        let text_most = (size as usize).saturating_sub(HEADER);
        match os.read_word(carried(16))? {
            QUIT => Ok(false),
            message::SELECTION_DIRECTORY => {
                (self.directory, _) = os.read_until(carried(20), text_most, |b| b < b' ')?;
                Ok(true)
            }
            message::ADD_SELECTION => {
                let (leaves, _) = os.read_until(carried(20), text_most, |b| b < b' ')?;
                for leaf in leaves.split(|&b| b == b' ').filter(|leaf| !leaf.is_empty()) {
                    let leaf = tairix_util::fallible::copied(leaf).ok_or_else(|| os.no_memory())?;
                    if self.leaves.len() >= LEAVES_MOST || self.leaves.try_reserve(1).is_err() {
                        return Err(os.no_memory());
                    }
                    self.leaves.push(leaf);
                }
                Ok(true)
            }
            message::ACTION if self.job.is_none() => self.begin(os, size),
            _ => Ok(true),
        }
    }

    /// The operation the message holds begun: whether there is one.
    fn begin(&mut self, os: &mut Os<'_>, size: u32) -> Result<bool, Fail> {
        let carried = |offset: usize| window::POLL + len32(offset);
        let Some(op) = Operation::of(os.read_word(carried(message::OPERATION_AT))?) else {
            return Ok(false);
        };
        let options = os.read_word(carried(message::OPTIONS_AT))?;
        let length = (size as usize)
            .saturating_sub(message::INFO_AT)
            .min(message::INFO_MOST);
        let mut info = Vec::new();
        info.try_reserve_exact(length).map_err(|_| os.no_memory())?;
        info.resize(length, 0);
        os.read_bytes(carried(message::INFO_AT), &mut info)?;
        let (directory, leaves) = (
            core::mem::take(&mut self.directory),
            core::mem::take(&mut self.leaves),
        );
        self.job =
            Some(Job::new(op, options, &info, directory, leaves).ok_or_else(|| os.no_memory())?);
        self.began = now(os)?;
        if options & (option::VERBOSE | option::CONFIRM) != 0 {
            self.reveal(os)?;
        }
        Ok(true)
    }

    /// A null event: a step of the work, and the window brought up to date.
    fn work(&mut self, os: &mut Os<'_>) -> Result<bool, Fail> {
        let Some(job) = self.job.as_mut() else {
            return Ok(true);
        };
        job.step(os)?;
        let time = now(os)?;
        let unseen = time.wrapping_sub(self.began) < UNSEEN_MOST;
        let (running, finished) = match job.state {
            State::Running => (true, None),
            State::Finished { aborted } => (false, Some(aborted)),
            _ => (false, None),
        };
        match finished {
            Some(true) => return Ok(false),
            Some(false) if !self.stays() => return Ok(false),
            _ => {}
        }
        if !(self.open || running && unseen) {
            self.updated = time;
            return self.reveal(os).map(|()| true);
        }
        // A step's change is shown no sooner than the screen can show it; a
        // change of state at once.
        if !running || time.wrapping_sub(self.updated) >= UPDATE_EVERY {
            self.updated = time;
            self.redraw(os)?;
        }
        Ok(true)
    }

    /// Whether the window stays at the work's end, to be answered.
    fn stays(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            job.op == Operation::Count || job.locked != 0 || job.options & option::VERBOSE != 0
        })
    }

    /// The window opened, what it shows brought up to date first.
    fn reveal(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let Some(handle) = self.window else {
            return Ok(());
        };
        self.open = true;
        self.redraw(os)?;
        window::open(os, handle)
    }

    /// `answer` given the work: whether the task goes on.
    fn answer(&mut self, os: &mut Os<'_>, answer: Answer) -> Result<bool, Fail> {
        let Some(job) = self.job.as_mut() else {
            return Ok(answer != Answer::Abort);
        };
        job.answer(os, answer)?;
        if matches!(job.state, State::Finished { aborted: true }) {
            return Ok(false);
        }
        self.redraw(os)?;
        Ok(true)
    }

    /// A click on one of the window's buttons acted on.
    fn click(&mut self, os: &mut Os<'_>) -> Result<bool, Fail> {
        let mut block = [0; 5];
        os.read_words(window::POLL, &mut block)?;
        if Some(block[3]) != self.window {
            return Ok(true);
        }
        let Some(&button) = self
            .shown
            .button(block[4])
            .and_then(|place| self.buttons.get(place))
        else {
            return Ok(true);
        };
        match button {
            Button::Answer(answer) => self.answer(os, answer),
            Button::Ok => Ok(false),
            Button::Run | Button::View => {
                let Some(State::Found(found)) = self.job.as_ref().map(|job| &job.state) else {
                    return Ok(true);
                };
                let (command, name): (&[u8], &[u8]) = if button == Button::Run {
                    (b"Filer_Run ", &found.path)
                } else {
                    let parent = found.path.iter().rposition(|&b| b == b'.').unwrap_or(0);
                    (b"Filer_OpenDir ", &found.path[..parent])
                };
                let line = tairix_util::fallible::joined(&[command, name])
                    .ok_or_else(|| os.no_memory())?;
                os.perform_line(&line)?;
                Ok(true)
            }
        }
    }

    /// What the window shows brought up to date with the work, where it is
    /// open.
    fn redraw(&mut self, os: &mut Os<'_>) -> Result<(), Fail> {
        let (Some(handle), true, Some(job)) = (self.window, self.open, self.job.as_ref()) else {
            return Ok(());
        };
        let operation = os.own_text(own, TITLES[job.op as usize], &[])?;
        let (state, buttons) = match &job.state {
            State::Running => (None, RUNNING),
            State::Asking(_) => (Some("Asking"), ASKING),
            State::Stopped(_) => (Some("Stopped"), STOPPED),
            State::Found(_) => (Some("Found"), FOUND),
            State::Finished { .. } => (Some("Finished"), FINISHED),
        };
        let title = match state {
            Some(state) => os.own_text(own, state, &[&operation])?,
            None => operation,
        };
        let path = match &job.state {
            State::Asking(object) | State::Found(object) => {
                tairix_util::fallible::copied(&object.path)
            }
            State::Stopped(why) => tairix_util::fallible::copied(why),
            State::Running => tairix_util::fallible::copied(&job.at),
            State::Finished { .. } => None,
        };
        let path = match path {
            Some(path) => path,
            None if job.locked != 0 => {
                let locked = number(os, u64::from(job.locked))?;
                os.own_text(own, "Locked", &[&locked])?
            }
            None => match job.selection() {
                (base, [only]) => tairix_util::fallible::joined(&[base, b".", only])
                    .ok_or_else(|| os.no_memory())?,
                (base, _) => os.own_text(own, "Many", &[base])?,
            },
        };
        let [first, second] = LINES[job.op as usize];
        let [a, b] = counts(job);
        let (a, b) = (number(os, a)?, number(os, b)?);
        let lines = [
            os.own_text(own, first, &[&a])?,
            os.own_text(own, second, &[&b])?,
        ];
        let mut labels: [Vec<u8>; window::BUTTONS_MOST] = Default::default();
        for (label, button) in labels.iter_mut().zip(buttons) {
            *label = os.own_text(own, button_token(*button), &[])?;
        }
        let shown_labels: Vec<&[u8]> = labels[..buttons.len()].iter().map(Vec::as_slice).collect();
        let view = View {
            title: &title,
            path: &path,
            lines: [&lines[0], &lines[1]],
            progress: progress(job),
            buttons: &shown_labels,
        };
        self.buttons = buttons;
        window::show(os, handle, &view, &mut self.shown)
    }
}

/// Each operation's title, as `Operation` numbers them.
const TITLES: [&str; 10] = [
    "Copy",
    "Move",
    "Delete",
    "Access",
    "SetType",
    "Count",
    "CopyMove",
    "CopyLocal",
    "Stamp",
    "Find",
];
/// The tokens of each operation's two lines of counts.
const LINES: [[&str; 2]; 10] = [
    ["BytesLeft", "FilesCopied"],
    ["Moved", "MoveLeft"],
    ["DirsDeleted", "FilesDeleted"],
    ["DirsChanged", "FilesChanged"],
    ["FilesTyped", "TypeLeft"],
    ["FilesCounted", "BytesCounted"],
    ["BytesLeft", "FilesMoved"],
    ["BytesLeft", "FilesCopied"],
    ["DirsStamped", "FilesStamped"],
    ["DirsSearched", "FilesSearched"],
];

/// The numbers `job`'s two lines show.
fn counts(job: &Job) -> [u64; 2] {
    let Counts { files, dirs, bytes } = job.done;
    let total = job.total;
    let objects = u64::from(files) + u64::from(dirs);
    match job.op {
        Operation::Copy | Operation::CopyMove | Operation::CopyLocal => {
            [total.bytes.saturating_sub(bytes), u64::from(files)]
        }
        Operation::Move | Operation::SetType => [
            objects,
            (u64::from(total.files) + u64::from(total.dirs)).saturating_sub(objects),
        ],
        Operation::Count => [u64::from(files), bytes],
        Operation::Delete | Operation::Access | Operation::Stamp | Operation::Find => {
            [u64::from(dirs), u64::from(files)]
        }
    }
}

/// How far `job` has got: the part done of the whole.
fn progress(job: &Job) -> (u64, u64) {
    if matches!(job.state, State::Finished { .. }) {
        return (1, 1);
    }
    if job.measuring() {
        return (0, 1);
    }
    let (done, total) = (job.done, job.total);
    if job.op.copies() && total.bytes != 0 {
        return (done.bytes, total.bytes);
    }
    (
        u64::from(done.files) + u64::from(done.dirs),
        u64::from(total.files) + u64::from(total.dirs),
    )
}

const fn button_token(button: Button) -> &'static str {
    match button {
        Button::Answer(Answer::Abort) => "Abort",
        Button::Answer(Answer::No) => "No",
        Button::Answer(Answer::Yes) => "Yes",
        Button::Answer(Answer::Quiet) => "Quiet",
        Button::Answer(Answer::Skip) => "Skip",
        Button::Answer(Answer::Retry) => "Retry",
        Button::Answer(Answer::Continue) => "Continue",
        Button::Run => "Run",
        Button::View => "View",
        Button::Ok => "OK",
    }
}
