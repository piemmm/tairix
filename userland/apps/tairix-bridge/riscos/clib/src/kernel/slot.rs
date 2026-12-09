//! The application's slot as RISC OS 5.30's library moves it for a client
//! whose stubs ask it to, and only in the desktop: the heap grown past its
//! end through the procedure the client registered, else through the
//! library's own, which grows the slot; and the slot put back to its size at
//! `_kernel_init` as the program ends.
//!
//! A client whose stubs do not ask, or one started outside the desktop, has
//! a heap that ends where `_kernel_init` was told the workspace does, and no
//! procedure is asked.

use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::{wimp, X};

use super::environment::{self, handler};
use super::statics::{at, Statics};

/// The `Wimp_ReadSysInfo` reason answering how many tasks run: none outside
/// the desktop.
const TASKS: u32 = 0;
/// What `Wimp_SlotSize` takes for the next slot to leave as it is.
const UNCHANGED: u32 = u32::MAX;
/// How far below the caller's SP a registered procedure is called, the word
/// it puts its memory's start in lying at its SP.
const PROCEDURE_BELOW_CALLER: u32 = 16;

/// The heap an extension is asked to grow: its next free byte and its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Heap {
    pub(crate) top: u32,
    pub(crate) limit: u32,
}

impl Heap {
    /// The words left between the top and the end.
    pub(crate) const fn left(self) -> u32 {
        self.limit.saturating_sub(self.top) / 4
    }
}

/// Memory an extension gained the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gained {
    /// Memory from the heap's end on, which moves to the address given.
    Joined(u32),
    /// Memory elsewhere, from the first address to the second.
    Apart(u32, u32),
}

/// `_kernel_init`'s note of the slot: the application space's end where the
/// desktop is running, nought where it is not.
pub(crate) fn note(os: &mut Os<'_>, statics: Statics) -> Result<(), Fail> {
    let mut info = Regs::default();
    info.r[0] = TASKS;
    let tasks = match os.perform(X | wimp::READ_SYS_INFO, &mut info) {
        Ok(()) => info.r[0],
        Err(Fail::Error(_)) => 0,
        Err(unwind) => return Err(unwind),
    };
    let end = space_end(os)?;
    statics.write(os, at::SLOT_AT_INIT, if tasks == 0 { 0 } else { end })
}

/// `bytes` more for `heap`: asked of the procedure the client registered,
/// else grown from the slot by the library's own; none where the client
/// does not let its slot move.
pub(crate) fn extend(
    os: &mut Os<'_>,
    statics: Statics,
    heap: Heap,
    bytes: u32,
) -> Result<Option<Gained>, Fail> {
    if managed(os, statics)?.is_none() {
        return Ok(None);
    }
    match statics.read(os, at::SLOT_EXTEND)? {
        0 => grown(os, heap, bytes),
        procedure => registered(os, procedure, heap, bytes),
    }
}

/// The program ending: the slot put back to its size at `_kernel_init`,
/// where the client let the library move it.
pub(crate) fn put_back(os: &mut Os<'_>, statics: Statics) -> Result<(), Fail> {
    if let Some(end) = managed(os, statics)? {
        set(os, end.wrapping_sub(APPLICATION))?;
    }
    Ok(())
}

/// The slot's end at `_kernel_init` where the client lets the library move
/// its slot: its stubs asked, and the desktop was running.
fn managed(os: &mut Os<'_>, statics: Statics) -> Result<Option<u32>, Fail> {
    let end = statics.read(os, at::SLOT_AT_INIT)?;
    if end == 0 {
        return Ok(None);
    }
    let asked = os.as_caller().read_byte(statics.field(at::SLOT_MANAGED))?;
    Ok((asked != 0).then_some(end))
}

/// The client's procedure asked for `bytes`, on its caller's stack with its
/// caller's SL and FP: the memory it answers with, joining the heap where
/// it starts at the heap's end.
fn registered(
    os: &mut Os<'_>,
    procedure: u32,
    heap: Heap,
    bytes: u32,
) -> Result<Option<Gained>, Fail> {
    let caller = os.registers();
    let sp = caller.r[13].wrapping_sub(PROCEDURE_BELOW_CALLER);
    os.as_caller().write_word(sp, 0)?;
    let mut call = Regs::default();
    call.r[0] = bytes;
    call.r[1] = sp;
    call.r[10] = caller.r[10];
    call.r[11] = caller.r[11];
    crate::client::call(os, procedure, &mut call, sp)?;
    let got = call.r[0];
    if got == 0 {
        return Ok(None);
    }
    let start = os.as_caller().read_word(sp)?;
    Ok(Some(if start == heap.limit {
        Gained::Joined(heap.limit.wrapping_add(got))
    } else {
        Gained::Apart(start, start.wrapping_add(got))
    }))
}

/// The library's own extension: the slot grown by what the heap lacks where
/// the heap ends at the slot's end; by `bytes` past the slot's end where
/// the heap ends below it and has nothing left; else nothing.
fn grown(os: &mut Os<'_>, heap: Heap, bytes: u32) -> Result<Option<Gained>, Fail> {
    let space = space_end(os)?;
    let joining = space == heap.limit;
    let from = if joining {
        heap.top
    } else if heap.top == heap.limit {
        space
    } else {
        return Ok(None);
    };
    let size = from.wrapping_add(bytes).wrapping_sub(APPLICATION);
    let Some(now) = set(os, size)? else {
        return Ok(None);
    };
    let end = APPLICATION.wrapping_add(now);
    Ok(if end <= space {
        None
    } else if joining {
        Some(Gained::Joined(end))
    } else {
        Some(Gained::Apart(space, end))
    })
}

/// The slot made `bytes` as the library's routine makes it, a memory limit
/// short of the application space's end lifted to it for the call and then
/// put back: the slot's size after, none where `Wimp_SlotSize` refused.
fn set(os: &mut Os<'_>, bytes: u32) -> Result<Option<u32>, Fail> {
    let [limit, ..] = environment::change(os, handler::MEMORY_LIMIT, [0; 3])?;
    let space = space_end(os)?;
    let lifted = limit != space;
    if lifted {
        environment::change(os, handler::MEMORY_LIMIT, [space, 0, 0])?;
    }
    let mut slot = Regs::default();
    slot.r[0] = bytes;
    slot.r[1] = UNCHANGED;
    let now = match os.perform(X | wimp::SLOT_SIZE, &mut slot) {
        Ok(()) => Some(slot.r[0]),
        Err(Fail::Error(_)) => None,
        Err(unwind) => return Err(unwind),
    };
    if lifted {
        environment::change(os, handler::MEMORY_LIMIT, [limit, 0, 0])?;
    }
    Ok(now)
}

/// The application space's end.
fn space_end(os: &mut Os<'_>) -> Result<u32, Fail> {
    Ok(environment::change(os, handler::APPLICATION_SPACE, [0; 3])?[0])
}
