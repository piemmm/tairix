//! The Filter Manager (`plans/RISCOS-EMULATOR.md` §9.1), as genuine RISC OS
//! 5.30 was probed calling its clients' filters: many over the Wimp's one of
//! each kind, its own routine registered as the Wimp's filter of a kind while
//! it holds any of that kind, each calling its clients' in turn, the newest
//! first, for every task or the one each names. A pre-filter is given the
//! mask the one before left; a post-filter the event's reason, unless its
//! mask leaves the event out, and a claim by any claims the event, though the
//! rest are still called. A rectangle filter is given the window's handle in
//! R0 and the rest as the Wimp gives them, and changes nothing; a copy filter
//! names no task, so is told of every copy. A filter is let go only by the
//! name pointer it was registered with.

use alloc::vec::Vec;

use tairix_riscos_kernel::module::{Builtin, Command, Swis, SWI_OUT_OF_RANGE};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::{chunk, task_manager, wimp, X};

use crate::filter::kind::{self, COPY, POST, POST_ICON, POST_RECTANGLE, PRE, RECTANGLE};
use crate::filter::{low_half, Routine, CLAIMED};
use crate::messages::UNKNOWN_FILTER;

/// Its SWIs, in their chunk's order: the pre- and post-filters' registers,
/// then their deregisters, then a register and a deregister for each other
/// kind.
const NAMES: &[&str] = &[
    "RegisterPreFilter",
    "RegisterPostFilter",
    "DeRegisterPreFilter",
    "DeRegisterPostFilter",
    "RegisterRectFilter",
    "DeRegisterRectFilter",
    "RegisterCopyFilter",
    "DeRegisterCopyFilter",
    "RegisterPostRectFilter",
    "DeRegisterPostRectFilter",
    "RegisterPostIconFilter",
    "DeRegisterPostIconFilter",
];

/// Each SWI's kind, and whether it registers rather than deregisters, by its
/// place in the chunk.
const ROLES: [(usize, bool); 12] = [
    (PRE, true),
    (POST, true),
    (PRE, false),
    (POST, false),
    (RECTANGLE, true),
    (RECTANGLE, false),
    (COPY, true),
    (COPY, false),
    (POST_RECTANGLE, true),
    (POST_RECTANGLE, false),
    (POST_ICON, true),
    (POST_ICON, false),
];
/// The most filters of one kind: a containment bound on what the session's
/// programs may have called on every poll.
const FILTERS_MOST: usize = 256;

/// A client's filter: the name pointer it was registered with, which
/// identifies it with its routine, the task it filters, nought for every
/// task, and the events a post-filter leaves out.
#[derive(Clone, Copy, Debug)]
struct Client {
    name: u32,
    routine: Routine,
    task: u32,
    mask: u32,
}

/// The clients of each kind, the newest last.
struct FilterManager {
    clients: [Vec<Client>; kind::COUNT],
}

/// The Filter Manager.
pub(crate) static FILTER_MANAGER: Builtin = Builtin {
    title: "FilterManager",
    help_name: Some("Filter Manager"),
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::FILTER_MANAGER,
        prefix: "Filter",
        names: NAMES,
        handler: perform,
    }),
    services: None,
    commands: &[Command::new(
        "Filters",
        (0, 0),
        "*Filters lists the filters the Filter Manager holds, by kind, the newest first, with the task each is for.",
        Some("Syntax: *Filters"),
        filters,
    )],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[pre, post, copy, rectangle, post_rectangle, post_icon],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

fn init(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.hold_extension(FilterManager {
        clients: Default::default(),
    })
}

/// Its routines taken back from the Wimp, then its clients let go.
fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    for kind in 0..kind::COUNT {
        if held(os, kind) > 0 {
            wimp_filter(os, kind, false)?;
        }
    }
    os.release_extension::<FilterManager>();
    Ok(())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    let Some(&(kind, registers)) = ROLES.get(offset as usize) else {
        return Err(os.error_with(SWI_OUT_OF_RANGE, &[FILTER_MANAGER.title.as_bytes()]));
    };
    let client = Client {
        name: regs.r[0],
        routine: Routine {
            address: regs.r[1],
            workspace: regs.r[2],
            bits: os.caller_bits(),
        },
        task: if kind == COPY { 0 } else { regs.r[3] },
        mask: if kind == POST { regs.r[4] } else { 0 },
    };
    if registers {
        register(os, kind, client)
    } else {
        deregister(os, kind, client)
    }
}

/// The clients of `kind` the Filter Manager holds.
fn held(os: &mut Os<'_>, kind: usize) -> usize {
    os.extension::<FilterManager>()
        .map_or(0, |manager| manager.clients[kind].len())
}

/// `work` done with the clients of `kind`, while the Filter Manager is live.
fn with_clients<T>(
    os: &mut Os<'_>,
    kind: usize,
    work: impl FnOnce(&mut Vec<Client>) -> T,
) -> Result<T, Fail> {
    match os.extension::<FilterManager>() {
        Some(manager) => Ok(work(&mut manager.clients[kind])),
        None => Err(os.no_memory()),
    }
}

/// `client` of `kind` registered: the Filter Manager's routine made the
/// Wimp's filter of the kind first where it is the kind's first.
fn register(os: &mut Os<'_>, kind: usize, client: Client) -> Result<(), Fail> {
    let room = with_clients(os, kind, |clients| {
        clients.len() < FILTERS_MOST && clients.try_reserve(1).is_ok()
    })?;
    if !room {
        return Err(os.no_memory());
    }
    if held(os, kind) == 0 {
        wimp_filter(os, kind, true)?;
    }
    with_clients(os, kind, |clients| clients.push(client))
}

/// The client of `kind` registered with `given`'s name pointer, routine, R12
/// and task let go: the Filter Manager's routine taken back from the Wimp
/// where it was the kind's last.
fn deregister(os: &mut Os<'_>, kind: usize, given: Client) -> Result<(), Fail> {
    let found = with_clients(os, kind, |clients| {
        let at = clients.iter().rposition(|client| {
            (
                client.name,
                client.routine.address,
                client.routine.workspace,
                client.task,
            ) == (
                given.name,
                given.routine.address,
                given.routine.workspace,
                given.task,
            )
        })?;
        clients.remove(at);
        Some(clients.is_empty())
    })?;
    match found {
        None => Err(os.own_error(crate::own, UNKNOWN_FILTER, &[])),
        Some(true) => wimp_filter(os, kind, false),
        Some(false) => Ok(()),
    }
}

/// Every filter registered for task `task` let go, as its closing down lets
/// them go on RISC OS 5.30, each kind left with none given back to the Wimp.
pub(crate) fn task_gone(os: &mut Os<'_>, task: u32) -> Result<(), Fail> {
    if os.extension::<FilterManager>().is_none() {
        return Ok(());
    }
    for kind in 0..kind::COUNT {
        let emptied = with_clients(os, kind, |clients| {
            let had = !clients.is_empty();
            clients.retain(|client| client.task == 0 || low_half(client.task) != low_half(task));
            had && clients.is_empty()
        })?;
        if emptied {
            wimp_filter(os, kind, false)?;
        }
    }
    Ok(())
}

/// The Filter Manager's routine for `kind` made the Wimp's filter of it, or,
/// for `on` false, taken back.
fn wimp_filter(os: &mut Os<'_>, kind: usize, on: bool) -> Result<(), Fail> {
    let routine = if on {
        os.routine_of(&FILTER_MANAGER, kind)
            .ok_or_else(|| os.no_memory())?
    } else {
        0
    };
    let mut set = Regs::default();
    set.r[..3].copy_from_slice(&[crate::len32(kind), routine, 0]);
    os.perform(X | wimp::REGISTER_FILTER, &mut set)
}

/// The clients of `kind` for the task whose handle's low half is `task`, the
/// newest first.
fn clients_for(os: &mut Os<'_>, kind: usize, task: u32) -> Result<Vec<Client>, Fail> {
    clients_where(os, kind, |client| {
        client.task == 0 || low_half(client.task) == task
    })
}

/// The clients of `kind` that `keep` keeps, the newest first.
fn clients_where(
    os: &mut Os<'_>,
    kind: usize,
    keep: impl Fn(&Client) -> bool,
) -> Result<Vec<Client>, Fail> {
    let found = with_clients(os, kind, |clients| {
        let mut found = Vec::new();
        found.try_reserve_exact(clients.len()).ok()?;
        found.extend(clients.iter().rev().filter(|client| keep(client)));
        Some(found)
    })?;
    found.ok_or_else(|| os.no_memory())
}

/// The Wimp's pre-filter: R0 the mask, R1 the poll block and R2 the low half
/// of the polling task's handle; R0 then the mask each client in turn left.
fn pre(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (block, task) = (regs.r[1], regs.r[2]);
    let mut mask = regs.r[0];
    for client in clients_for(os, PRE, task)? {
        mask = client.routine.call(os, [mask, block, task])?;
    }
    regs.r[0] = mask;
    Ok(())
}

/// The Wimp's post-filter: R0 the event's reason, R1 its block and R2 the low
/// half of the polling task's handle; R0 then the reason the clients left,
/// or -1 where any claimed it.
fn post(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (block, task) = (regs.r[1], regs.r[2]);
    let mut reason = regs.r[0];
    let mut claimed = false;
    for client in clients_for(os, POST, task)? {
        if reason < 32 && client.mask & (1 << reason) != 0 {
            continue;
        }
        match client.routine.call(os, [reason, block, task])? {
            CLAIMED => claimed = true,
            left => reason = left,
        }
    }
    regs.r[0] = if claimed { CLAIMED } else { reason };
    Ok(())
}

/// The Wimp's rectangle filter of `kind`, its registers left as they were:
/// R2 the low half of the window's task's handle, R6 to R9 the rectangle and
/// R10 the window's handle less one. Each client for that task is entered
/// with R0 the window's handle and the rest as given.
fn rectangles(os: &mut Os<'_>, kind: usize, regs: &Regs) -> Result<(), Fail> {
    for client in clients_for(os, kind, regs.r[2])? {
        let mut given = *regs;
        given.r[0] = regs.r[10].wrapping_add(1);
        client.routine.enter(os, &mut given)?;
    }
    Ok(())
}

/// The Wimp's copy filter: R2 to R5 the destination and R6 to R9 the source;
/// every client is told, none naming a task.
fn copy(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    rectangles(os, COPY, regs)
}

fn rectangle(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    rectangles(os, RECTANGLE, regs)
}

fn post_rectangle(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    rectangles(os, POST_RECTANGLE, regs)
}

fn post_icon(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    rectangles(os, POST_ICON, regs)
}

/// The kinds in the order `*Filters` lists them, with each one's title.
const LISTED: [(usize, &str); kind::COUNT] = [
    (PRE, "FiltersPre"),
    (POST, "FiltersPost"),
    (RECTANGLE, "FiltersRect"),
    (POST_RECTANGLE, "FiltersPostRect"),
    (POST_ICON, "FiltersPostIcon"),
    (COPY, "FiltersCopy"),
];
/// `*Filters`' columns, as RISC OS 5.30 lays them out: a filter's name,
/// then its task's but a copy filter's, then a post-filter's mask; a name
/// cut to three short of its column.
const NAME_COLUMN: usize = 20;
const TASK_COLUMN: usize = 24;
const CUT: usize = 3;
const NEW_LINE: &[u8] = b"\n\r";

/// `*Filters`: each kind's clients, the newest first, each named with its
/// task's name, which the Task Manager gives, and a post-filter's mask.
fn filters(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let filter = os.own_text(crate::own, "FiltersFilter", &[])?;
    let task = os.own_text(crate::own, "FiltersTask", &[])?;
    let mask = os.own_text(crate::own, "FiltersMask", &[])?;
    let every = os.own_text(crate::own, "FiltersEvery", &[])?;
    for (n, &(kind, title)) in LISTED.iter().enumerate() {
        if n > 0 {
            os.write_text(NEW_LINE)?;
        }
        let title = os.own_text(crate::own, title, &[])?;
        os.write_text(&title)?;
        os.write_text(NEW_LINE)?;
        let headings = [
            (&filter, NAME_COLUMN),
            (&task, TASK_COLUMN),
            (&mask, TASK_COLUMN),
        ];
        let headings = &headings[..match kind {
            COPY => 1,
            POST => 3,
            _ => 2,
        }];
        for ruled in [false, true] {
            for &(heading, width) in headings {
                let rule = [b'-'; TASK_COLUMN];
                let shown = if ruled {
                    &rule[..heading.len().min(TASK_COLUMN)]
                } else {
                    heading
                };
                column(os, shown, width)?;
            }
            os.write_text(NEW_LINE)?;
        }
        for client in clients_where(os, kind, |_| true)? {
            let (name, _) = os.read_until(client.name, NAME_COLUMN - CUT, |b| b < b' ')?;
            column(os, &name, NAME_COLUMN)?;
            match (kind, client.task) {
                (COPY, _) => {}
                (_, 0) => column(os, &every, TASK_COLUMN)?,
                (_, task) => {
                    let owner = task_name(os, task)?;
                    column(os, &owner, TASK_COLUMN)?;
                }
            }
            if kind == POST {
                let mut digits = [0; 8];
                tairix_digits::hex::fill_upper(&mut digits, u64::from(client.mask));
                os.write_text(&digits)?;
            }
            os.write_text(NEW_LINE)?;
        }
    }
    Ok(())
}

/// `text`, cut to three short of `width`, then spaces to `width`.
fn column(os: &mut Os<'_>, text: &[u8], width: usize) -> Result<(), Fail> {
    let shown = &text[..text.len().min(width - CUT)];
    os.write_text(shown)?;
    os.write_text(&[b' '; TASK_COLUMN][..width - shown.len()])
}

/// The name of the task `task` names, as the Task Manager gives it, cut to
/// fit its column; its refusal where it names none.
fn task_name(os: &mut Os<'_>, task: u32) -> Result<Vec<u8>, Fail> {
    let mut regs = Regs::default();
    regs.r[0] = task;
    os.perform(X | task_manager::TASK_NAME_FROM_HANDLE, &mut regs)?;
    Ok(os.read_until(regs.r[0], TASK_COLUMN - CUT, |b| b < b' ')?.0)
}
