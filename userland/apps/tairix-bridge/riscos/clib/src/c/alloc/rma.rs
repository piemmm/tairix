//! A module's blocks where its library is called in a privileged mode, as
//! RISC OS 5.30's takes them there: each a block of the RMA of its own,
//! claimed and freed through `OS_Module` and resized by its extension, which
//! moves a block it cannot grow where it stands.

use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{HEAP, MODULE, READ_DYNAMIC_AREA};
use tairix_riscos_kernel::swi::X;

/// The word ahead of a block of the RMA that its size, that word counted, is
/// kept in.
const SIZE_WORD: u32 = 4;
const EXTEND_BLOCK: u32 = 13;
const CLAIM_ALIGNED: u32 = 24;
const READ_BLOCK_SIZE: u32 = 6;
const RMA_AREA: u32 = 1;

/// A block of `size` bytes, or nought where the RMA has no room.
pub(super) fn claim(os: &mut Os<'_>, size: u32) -> Result<u32, Fail> {
    refused_as_nought(os.rma_claim(size))
}

/// A block of `size` bytes on `alignment`, a power of two, or nought where
/// the RMA has no room.
pub(super) fn claim_aligned(os: &mut Os<'_>, size: u32, alignment: u32) -> Result<u32, Fail> {
    let mut regs = Regs::default();
    regs.r[0] = CLAIM_ALIGNED;
    regs.r[3] = size;
    regs.r[4] = alignment;
    refused_as_nought(os.perform(X | MODULE, &mut regs).map(|()| regs.r[2]))
}

/// `block` given back. A block the RMA does not hold is left alone, as
/// `free`, which answers nothing, leaves it.
pub(super) fn free(os: &mut Os<'_>, block: u32) -> Result<(), Fail> {
    match os.rma_free(block) {
        Ok(()) | Err(Fail::Error(_)) => Ok(()),
        Err(unwind) => Err(unwind),
    }
}

/// The bytes `block` holds for its data; none where the RMA holds no such
/// block.
pub(super) fn held(os: &mut Os<'_>, block: u32) -> Result<Option<u32>, Fail> {
    let mut area = Regs::default();
    area.r[0] = RMA_AREA;
    os.perform(X | READ_DYNAMIC_AREA, &mut area)?;
    let mut read = Regs::default();
    read.r[0] = READ_BLOCK_SIZE;
    read.r[1] = area.r[0];
    read.r[2] = block;
    match os.perform(X | HEAP, &mut read) {
        Ok(()) => Ok(Some(read.r[3].saturating_sub(SIZE_WORD))),
        Err(Fail::Error(_)) => Ok(None),
        Err(unwind) => Err(unwind),
    }
}

/// `block` resized to hold `n` bytes: where it now is. Nought, the block as
/// it was, where the RMA has no room or holds no such block.
pub(super) fn resized(os: &mut Os<'_>, block: u32, n: u32) -> Result<u32, Fail> {
    let Some(held) = held(os, block)? else {
        return Ok(0);
    };
    let mut regs = Regs::default();
    regs.r[0] = EXTEND_BLOCK;
    regs.r[2] = block;
    regs.r[3] = n.wrapping_sub(held);
    refused_as_nought(os.perform(X | MODULE, &mut regs).map(|()| regs.r[2]))
}

fn refused_as_nought(claimed: Result<u32, Fail>) -> Result<u32, Fail> {
    match claimed {
        Ok(block) => Ok(block),
        Err(Fail::Error(_)) => Ok(0),
        Err(unwind) => Err(unwind),
    }
}
