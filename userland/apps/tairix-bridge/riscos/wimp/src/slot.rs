//! Application memory as the Window Manager answers for it. The current slot
//! is the application space below the memory limit. In the desktop a program
//! changes its own, a task or not, wholly or not at all, drawing on the free
//! pool, and every task is told of a task's change; outside it, in the
//! kernel's own context, a program that is no task has its slot left as it
//! is, as has one whose memory limit is not its slot's end, as RISC OS 5.30
//! leaves them. The next is the size the next application is given, kept in
//! whole pages.

use tairix_riscos_kernel::error::BAD_PARAMETERS;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::FREE_POOL;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::environment::APPLICATION_SPACE;
use tairix_riscos_kernel::swi::os::{
    CHANGE_DYNAMIC_AREA, CHANGE_ENVIRONMENT, GET_ENV, READ_DYNAMIC_AREA, READ_MEM_MAP_INFO,
};
use tairix_riscos_kernel::swi::X;
use tairix_util::fmt::format_i32;

use crate::message;
use crate::messages::NO_ROOM;

/// The next slot until one is set, as RISC OS 5 starts it.
pub(crate) const FIRST_NEXT: u32 = 0x10_0000;
/// What `Wimp_SlotSize` takes for a slot to leave as it is.
const UNCHANGED: u32 = u32::MAX;
/// `*WimpSlot`'s template, and the room its reading takes.
const KEYS: &[u8] = b"min,max,next\0";
const ROOM: u32 = 256;

/// `Wimp_SlotSize`: R0 the caller's current slot and R1 the next, each
/// unless [`UNCHANGED`]; R0 to R2 then the current slot, the next and the
/// free pool's size as it stood before the call, as RISC OS 5.30 gives it.
pub(crate) fn slot_size(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let free = free_pool(os)?;
    if regs.r[1] != UNCHANGED {
        set_next(os, regs.r[1])?;
    }
    if regs.r[0] != UNCHANGED {
        change_own(os, regs.r[0])?;
    }
    regs.r[0] = current(os)?;
    regs.r[1] = crate::with(os, |wimp| wimp.next)?;
    regs.r[2] = free;
    Ok(())
}

/// The caller's slot made `bytes` where it may change: a task's, or in the
/// desktop that of a program that is no task.
fn change_own(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    let task = crate::caller_task(os)?;
    if task.is_some() || !os.in_kernel_context() {
        resize(os, task, bytes)?;
    }
    Ok(())
}

/// The caller's slot made `bytes`, rounded up to whole pages, where its
/// memory limit is its slot's end and the machine has room for it; a task's
/// new size then told to every task, the room to tell them found first.
fn resize(os: &mut Os<'_>, task: Option<u32>, bytes: u32) -> Result<(), Fail> {
    let was = current(os)?;
    let mut space = Regs::default();
    space.r[0] = APPLICATION_SPACE;
    os.perform(X | CHANGE_ENVIRONMENT, &mut space)?;
    let mut most = Regs::default();
    most.r[0] = u32::MAX;
    os.perform(X | READ_DYNAMIC_AREA, &mut most)?;
    if APPLICATION.wrapping_add(was) != space.r[1] || bytes > most.r[2] {
        return Ok(());
    }
    let wanted = round_to_pages(bytes, page_size(os)?);
    if wanted == was {
        return Ok(());
    }
    // The Wimp changes the slot as the active object itself, as RISC OS 5's
    // does, so neither the task nor the module it runs is asked whether its
    // memory may move.
    let own = os
        .module_code_of(&crate::WINDOW_MANAGER)
        .ok_or_else(|| os.no_memory())?;
    // RISC OS 5.30 tells no task of the change to a program that is none.
    let told = match task {
        Some(task) => {
            let notice =
                message::made(message::SLOT_SIZE, &[0; 8], task).ok_or_else(|| os.no_memory())?;
            let room =
                crate::with_tasks(os, |tasks| tasks.queue.keep())?.ok_or_else(|| os.no_memory())?;
            Some((notice, room))
        }
        None => None,
    };
    let mut change = Regs::default();
    change.r[0] = FREE_POOL;
    change.r[1] = was.wrapping_sub(wanted);
    let moved = os.as_active_object(own, |os| os.perform(X | CHANGE_DYNAMIC_AREA, &mut change));
    // A grow the free pool cannot meet moves nothing, and the slot is left.
    match (moved, told) {
        (_, None) => Ok(()),
        (Err(_), Some((_, room))) => crate::with_tasks(os, |tasks| tasks.queue.give_back(room)),
        (Ok(()), Some((mut notice, room))) => {
            let sizes = current(os).and_then(|now| Ok((now, crate::with(os, |wimp| wimp.next)?)));
            crate::with_tasks(os, |tasks| match sizes {
                Ok((now, next)) => {
                    notice.set_data_word(0, now);
                    notice.set_data_word(1, next);
                    tasks.notify_in(room, notice);
                }
                Err(_) => tasks.queue.give_back(room),
            })?;
            sizes.map(drop)
        }
    }
}

/// `*WimpSlot`: the current slot grown to `-min` and shrunk to `-max` as
/// `Wimp_SlotSize` changes it, a `-min` it still falls short of refused, then
/// `-next` set, in that order, so a refusal sets nothing after it. A line
/// begun by a name it does not know is refused, as RISC OS 5 refuses it,
/// though `OS_ReadArgs` stops there without an error.
pub(crate) fn wimp_slot(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = regs.r[0];
    os.with_read_args(KEYS, tail, ROOM, |os, buffer, end| {
        if end < tail {
            return Err(os.error(BAD_PARAMETERS));
        }
        let mut given = [0; 3];
        os.read_words(buffer, &mut given)?;
        let [min, max, next] = given;
        if min != 0 {
            let min = os.size_given(min)?;
            if min > current(os)? {
                change_own(os, min)?;
            }
            if min > current(os)? {
                return Err(no_room(os, min));
            }
        }
        if max != 0 {
            let max = os.size_given(max)?;
            if max < current(os)? {
                change_own(os, max)?;
            }
        }
        if next != 0 {
            let next = os.size_given(next)?;
            set_next(os, next)?;
        }
        Ok(())
    })
}

/// `Wimp_Extend` 15: R0 the current slot, R1 the next and R2 the free pool,
/// each in pages, as RISC OS 5.30 gives them.
pub(crate) fn in_pages(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let page = page_size(os)?.max(1);
    let next = crate::with(os, |wimp| wimp.next)?;
    regs.r[0] = current(os)? / page;
    regs.r[1] = next / page;
    regs.r[2] = free_pool(os)? / page;
    Ok(())
}

/// The application space below the memory limit.
pub(crate) fn current(os: &mut Os<'_>) -> Result<u32, Fail> {
    let mut env = Regs::default();
    os.perform(X | GET_ENV, &mut env)?;
    Ok(env.r[1].wrapping_sub(APPLICATION))
}

fn free_pool(os: &mut Os<'_>) -> Result<u32, Fail> {
    let mut pool = Regs::default();
    pool.r[0] = FREE_POOL;
    os.perform(X | READ_DYNAMIC_AREA, &mut pool)?;
    Ok(pool.r[1])
}

/// The next slot set to `bytes` rounded up to whole pages, a size within a
/// page of the top wrapping to nought as RISC OS 5's does.
fn set_next(os: &mut Os<'_>, bytes: u32) -> Result<(), Fail> {
    let next = round_to_pages(bytes, page_size(os)?);
    crate::with(os, |wimp| wimp.next = next)
}

/// The machine's page size, as `OS_ReadMemMapInfo` gives it.
fn page_size(os: &mut Os<'_>) -> Result<u32, Fail> {
    let mut map = Regs::default();
    os.perform(X | READ_MEM_MAP_INFO, &mut map)?;
    Ok(map.r[0])
}

/// `bytes` rounded up to a whole number of the power-of-two `page`, wrapping.
const fn round_to_pages(bytes: u32, page: u32) -> u32 {
    let within = page.wrapping_sub(1);
    bytes.wrapping_add(within) & !within
}

/// "Not enough memory to start", `bytes` shown in kibibytes as RISC OS 5
/// shows them: as a signed word, rounded down.
fn no_room(os: &mut Os<'_>, bytes: u32) -> Fail {
    let mut text = [0; 12];
    let kibibytes = format_i32(bytes.cast_signed() >> 10, &mut text);
    os.own_error(crate::own, NO_ROOM, &[kibibytes.as_bytes()])
}

#[cfg(test)]
mod tests;
