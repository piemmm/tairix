//! `Wimp_ClaimFreeMemory` (`plans/RISCOS-EMULATOR.md` §9.1), as RISC OS 5.30
//! was probed lending it: a dynamic area of the Wimp's own, made at the
//! first claim, grown from the free pool to what a claim asks up to 4 MB,
//! privileged code's alone, and left as large by a release. One claimant
//! holds it at a time: a claim while it is held is given nothing, and one
//! past the area's most is refused with that most. The free pool may take
//! its pages back while no one holds it, and a claimant's end lets it go.

use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::memory::{handler_reason, AreaFlags, FREE_POOL};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{CHANGE_DYNAMIC_AREA, DYNAMIC_AREA};
use tairix_riscos_kernel::swi::X;

/// The most the area holds.
const AREA_MOST: u32 = 4 << 20;
/// The access privilege that gives User mode none.
const NO_USER_ACCESS: u32 = 2;
const FLAGS: u32 = NO_USER_ACCESS | AreaFlags::SHRINKABLE;
const TITLE: &[u8] = b"Wimp_ClaimFreeMemory workspace\0";
/// `OS_DynamicArea`'s reasons.
const CREATE: u32 = 0;
const REMOVE: u32 = 1;

/// The area, once made, and the context holding it.
#[derive(Default)]
pub(crate) struct Lent {
    area: Option<(u32, u32)>,
    held: Option<ContextId>,
}

/// The claimant's mark, whose end lets the claim go.
struct Claimant;

/// `Wimp_ClaimFreeMemory`: R0 nought lets the claim go; otherwise R1 bytes
/// are claimed, R0 and R2 the area's base and R1 its size, or R0 and R2
/// nought, with R1 the most a claim could have been given.
pub(crate) fn claim_free_memory(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if regs.r[0] == 0 {
        release(os)?;
        return Ok(());
    }
    let wanted = regs.r[1];
    if crate::with(os, |wimp| wimp.lent.held.is_some())? {
        regs.r[..3].copy_from_slice(&[0, 0, 0]);
        return Ok(());
    }
    if wanted > AREA_MOST {
        regs.r[..3].copy_from_slice(&[0, AREA_MOST, 0]);
        return Ok(());
    }
    let (number, base) = area(os)?;
    let (_, size) = os.area_extent(number)?;
    if wanted > size {
        let mut grow = Regs::default();
        grow.r[..2].copy_from_slice(&[number, wanted - size]);
        if os.perform(X | CHANGE_DYNAMIC_AREA, &mut grow).is_err() {
            let (_, free) = os.area_extent(FREE_POOL)?;
            let (_, size) = os.area_extent(number)?;
            regs.r[..3].copy_from_slice(&[0, size.saturating_add(free).min(AREA_MOST), 0]);
            return Ok(());
        }
    }
    let (_, size) = os.area_extent(number)?;
    os.hold_context_extension(Claimant, |os, _| {
        let _ = crate::with(os, |wimp| wimp.lent.held = None);
    })?;
    let context = os.context();
    crate::with(os, |wimp| wimp.lent.held = Some(context))?;
    regs.r[..3].copy_from_slice(&[base, size, base]);
    Ok(())
}

/// The claim let go, whoever lets it go.
fn release(os: &mut Os<'_>) -> Result<(), Fail> {
    os.release_extension::<Claimant>();
    crate::with(os, |wimp| wimp.lent.held = None)
}

/// The area's number and base, made at the first claim.
fn area(os: &mut Os<'_>) -> Result<(u32, u32), Fail> {
    if let Some(made) = crate::with(os, |wimp| wimp.lent.area)? {
        return Ok(made);
    }
    let handler = os
        .routine_of(&crate::WINDOW_MANAGER, crate::routine::FREE_MEMORY_AREA)
        .ok_or_else(|| os.no_memory())?;
    let title = os.scratch_text(TITLE)?;
    let mut create = Regs::default();
    create.r[..9].copy_from_slice(&[
        CREATE,
        u32::MAX,
        0,
        u32::MAX,
        FLAGS,
        AREA_MOST,
        handler,
        0,
        title,
    ]);
    os.perform(X | DYNAMIC_AREA, &mut create)?;
    let made = (create.r[1], create.r[3]);
    crate::with(os, |wimp| wimp.lent.area = Some(made))?;
    Ok(made)
}

/// The area removed, as the Window Manager goes.
pub(crate) fn remove(os: &mut Os<'_>) -> Result<(), Fail> {
    release(os)?;
    let Some((number, _)) = crate::with(os, |wimp| wimp.lent.area.take())? else {
        return Ok(());
    };
    let mut remove = Regs::default();
    remove.r[..2].copy_from_slice(&[REMOVE, number]);
    os.perform(X | DYNAMIC_AREA, &mut remove)
}

/// The area's handler: it grows as it is asked, and shrinks for the free
/// pool only while no one holds it.
pub(crate) fn area_handler(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let held = crate::with(os, |wimp| wimp.lent.held.is_some())?;
    match regs.r[0] {
        handler_reason::PRE_SHRINK => {
            if held {
                regs.r[3] = 0;
            }
        }
        handler_reason::TEST_SHRINK => regs.r[3] = if held { 0 } else { regs.r[4] },
        _ => {}
    }
    Ok(())
}
