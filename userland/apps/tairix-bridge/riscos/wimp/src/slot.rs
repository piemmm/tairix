//! Application memory as the Window Manager answers for it outside the
//! desktop. The current slot is the application space below the memory
//! limit, the application's own, which only a task's slot would change; the
//! next is the size the next application is given, kept in whole pages.

use tairix_riscos_kernel::error::BAD_PARAMETERS;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::FREE_POOL;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{GET_ENV, READ_DYNAMIC_AREA, READ_MEM_MAP_INFO};
use tairix_riscos_kernel::swi::X;
use tairix_util::fmt::format_i32;

use crate::messages::NO_ROOM;

/// The next slot until one is set, as RISC OS 5 starts it.
pub(crate) const FIRST_NEXT: u32 = 0x10_0000;
/// What `Wimp_SlotSize` takes for a slot to leave as it is.
const UNCHANGED: u32 = u32::MAX;
/// `*WimpSlot`'s template, and the room its reading takes.
const KEYS: &[u8] = b"min,max,next\0";
const ROOM: u32 = 256;

/// `Wimp_SlotSize`: R1 the next slot, unless [`UNCHANGED`]; R0 to R2 then
/// the current slot, the next and the free pool's size. R0's asking for a
/// current slot is a task's to make, so it changes nothing here.
pub(crate) fn slot_size(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if regs.r[1] != UNCHANGED {
        set_next(os, regs.r[1])?;
    }
    regs.r[0] = current(os)?;
    regs.r[1] = crate::with(os, |wimp| wimp.next)?;
    regs.r[2] = free_pool(os)?;
    Ok(())
}

/// `*WimpSlot`: `-min` refused where it is past the current slot, `-max`
/// read, and `-next` set, in that order, so a refusal sets nothing after it.
/// A line begun by a name it does not know is refused, as RISC OS 5 refuses
/// it, though `OS_ReadArgs` stops there without an error.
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
                return Err(no_room(os, min));
            }
        }
        if max != 0 {
            os.size_given(max)?;
        }
        if next != 0 {
            let next = os.size_given(next)?;
            set_next(os, next)?;
        }
        Ok(())
    })
}

/// The application space below the memory limit.
fn current(os: &mut Os<'_>) -> Result<u32, Fail> {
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
    let mut map = Regs::default();
    os.perform(X | READ_MEM_MAP_INFO, &mut map)?;
    let next = round_to_pages(bytes, map.r[0]);
    crate::with(os, |wimp| wimp.next = next)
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
