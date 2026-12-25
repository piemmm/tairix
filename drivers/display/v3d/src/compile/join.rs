//! Blocks joined into the straight runs they make: one that alone passes to
//! the next, by falling into it, takes that block's instructions after its
//! own, so the schedule pairs across what was only a structured construct's
//! edge.

use alloc::vec::Vec;

use super::mach::{Exit, MBlock};
use super::{filled, push, Refusal};

/// `blocks` with each run of them no branch lands within made one, every
/// branch aimed at what its block became.
pub(super) fn join(blocks: Vec<MBlock>) -> Result<Vec<MBlock>, Refusal> {
    let mut landed = filled(blocks.len(), false)?;
    for block in &blocks {
        if let Some(Exit::Branch {
            target, otherwise, ..
        }) = block.exit
        {
            for to in [Some(target), otherwise].into_iter().flatten() {
                *landed.get_mut(to as usize).ok_or(Refusal::Malformed)? = true;
            }
        }
    }
    let mut joined: Vec<MBlock> = Vec::new();
    // What each block became.
    let mut became: Vec<u32> = Vec::new();
    for (block, landed) in blocks.into_iter().zip(landed) {
        let falls = |last: &&mut MBlock| matches!(last.exit, Some(Exit::Next) | None);
        match joined.last_mut().filter(falls).filter(|_| !landed) {
            Some(last) => {
                last.insts
                    .try_reserve(block.insts.len())
                    .map_err(|_| Refusal::OutOfMemory)?;
                last.insts.extend(block.insts);
                last.exit = block.exit;
            }
            None => push(&mut joined, block)?,
        }
        let at = joined.len().checked_sub(1).ok_or(Refusal::Malformed)?;
        push(&mut became, u32::try_from(at).map_err(|_| Refusal::Budget)?)?;
    }
    let aim = |to: &mut u32| -> Result<(), Refusal> {
        *to = *became.get(*to as usize).ok_or(Refusal::Malformed)?;
        Ok(())
    };
    for block in &mut joined {
        if let Some(Exit::Branch {
            target, otherwise, ..
        }) = &mut block.exit
        {
            aim(target)?;
            otherwise.as_mut().map_or(Ok(()), aim)?;
        }
    }
    Ok(joined)
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod tests;
