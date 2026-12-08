//! The Task Manager's SWIs (`plans/RISCOS-EMULATOR.md` §9.1), as genuine
//! RISC OS 5.30 was probed answering them. Its window is the session window,
//! which the front end draws; its task is the Wimp's own
//! ([`crate::quit::TASK_MANAGER`]).

use alloc::vec::Vec;

use tairix_riscos_kernel::module::{Builtin, Swis, SWI_OUT_OF_RANGE};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::{chunk, task_manager};

use crate::quit::TASK_MANAGER;

/// Its SWIs, in their chunk's order.
const NAMES: &[&str] = &[
    "TaskNameFromHandle",
    "EnumerateTasks",
    "Shutdown",
    "StartTask",
];

const TASK_NAME_FROM_HANDLE: u32 = task_manager::TASK_NAME_FROM_HANDLE - chunk::TASK_MANAGER;
const ENUMERATE_TASKS: u32 = task_manager::ENUMERATE_TASKS - chunk::TASK_MANAGER;
const SHUTDOWN: u32 = task_manager::SHUTDOWN - chunk::TASK_MANAGER;
const START_TASK: u32 = task_manager::START_TASK - chunk::TASK_MANAGER;

/// The bytes of each task `TaskManager_EnumerateTasks` gives: its handle,
/// its name's address, its slot's bytes and its flags.
const ENTRY_BYTES: u32 = 16;
/// An entry's flag for a task a module started.
const MODULE_TASK: u32 = 1;
/// `TaskManager_EnumerateTasks`'s R0 once every task is given.
const DONE: u32 = u32::MAX;

/// The Task Manager.
pub(crate) static TASK_MANAGER_MODULE: Builtin = Builtin {
    title: "TaskManager",
    help_name: Some("Task Manager"),
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::TASK_MANAGER,
        prefix: "TaskManager",
        names: NAMES,
        handler: perform,
    }),
    services: None,
    commands: &[],
    init: None,
    finalise: None,
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        TASK_NAME_FROM_HANDLE => task_name_from_handle(os, regs),
        ENUMERATE_TASKS => enumerate_tasks(os, regs),
        SHUTDOWN => shutdown(os),
        START_TASK => start_task(os, regs),
        _ => Err(os.error_with(SWI_OUT_OF_RANGE, &[TASK_MANAGER_MODULE.title.as_bytes()])),
    }
}

/// A task as the Task Manager lists it: its handle, its name's address, its
/// context's slot where it is an application, and whether a module started
/// it.
struct Listed {
    handle: u32,
    name_at: u32,
    slot: Option<tairix_riscos_kernel::context::ContextId>,
    module: bool,
}

/// Every task in the Task Manager's order, as genuine RISC OS 5.30 lists
/// them: the applications, then the tasks modules started, the Task
/// Manager's own first.
fn listed(os: &mut Os<'_>) -> Result<Vec<Listed>, Fail> {
    let listed = crate::with(os, |wimp| {
        let tasks = || wimp.tasks.tasks();
        let mut listed = Vec::new();
        listed.try_reserve_exact(tasks().count() + 1).ok()?;
        let entry = |task: &crate::task::Task| Listed {
            handle: task.handle,
            name_at: task.name_at,
            slot: (!task.module).then_some(task.context),
            module: task.module,
        };
        listed.extend(tasks().filter(|task| !task.module).map(entry));
        listed.push(Listed {
            handle: TASK_MANAGER,
            name_at: wimp.task_manager_name,
            slot: None,
            module: true,
        });
        listed.extend(tasks().filter(|task| task.module).map(entry));
        Some(listed)
    })?;
    listed.ok_or_else(|| os.no_memory())
}

/// `TaskManager_TaskNameFromHandle`: R0 the name of task R0.
fn task_name_from_handle(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = regs.r[0];
    let name_at = crate::with(os, |wimp| {
        if handle == TASK_MANAGER {
            Some(wimp.task_manager_name)
        } else {
            wimp.tasks.task(handle).map(|task| task.name_at)
        }
    })?;
    let Some(name_at) = name_at else {
        return Err(os.own_error(crate::own, crate::messages::TASK_NOT_KNOWN, &[]));
    };
    regs.r[0] = name_at;
    Ok(())
}

/// `TaskManager_EnumerateTasks`: from the place R0 names, nought for the
/// first, as many tasks as R1's block of R2 bytes holds; R0 then the place
/// to go on from, or -1 once every task is given, R1 past the last and R2
/// the bytes left.
fn enumerate_tasks(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let listed = listed(os)?;
    let (mut place, mut at, mut room) = (regs.r[0], regs.r[1], regs.r[2]);
    for task in listed.iter().skip(place as usize) {
        if room < ENTRY_BYTES {
            break;
        }
        let slot = task
            .slot
            .and_then(|context| os.slot_bytes_of(context))
            .unwrap_or(0);
        let flags = if task.module { MODULE_TASK } else { 0 };
        os.write_words(at, &[task.handle, task.name_at, slot, flags])?;
        place += 1;
        at += ENTRY_BYTES;
        room -= ENTRY_BYTES;
    }
    regs.r[0] = if place as usize >= listed.len() {
        DONE
    } else {
        place
    };
    regs.r[1] = at;
    regs.r[2] = room;
    Ok(())
}

/// `TaskManager_Shutdown`: the desktop quit, every task asked first; a quit
/// already in progress goes on as it is.
fn shutdown(os: &mut Os<'_>) -> Result<(), Fail> {
    crate::with_tasks(os, |tasks| {
        tasks.quit_desktop();
    })
}

/// `TaskManager_StartTask`: R0's command started later, in a context of its
/// own, the caller going on at once.
fn start_task(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let line = os.read_text(regs.r[0], crate::start::COMMAND_MOST)?;
    let slot = crate::with(os, |wimp| wimp.next)?;
    os.ask_start(&line, slot, false)?;
    Ok(())
}
