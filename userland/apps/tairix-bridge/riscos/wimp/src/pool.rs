//! The Window Manager's sprite pools as RISC OS 5's answer outside the
//! desktop: the ROM pool of the module's own sprites, and the RAM pool sprite
//! files are merged into by `*IconSprites` and `Wimp_SpriteOp` 11. A name is
//! looked for in the RAM pool, then the ROM pool, or the other way round as
//! `*Configure WimpSpritePrecedence` sets it. Before a merge the RAM pool
//! grows by the file's length; once merged it is cut back to hold exactly its
//! sprites, and a refused merge leaves it grown, as RISC OS 5's does.

use alloc::vec::Vec;

use tairix_image::sprite_area as block;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{file, FILE, SPRITE_OP};
use tairix_riscos_kernel::swi::sprite_op::{BY_NAME, READ_INFO, REASON};
use tairix_riscos_kernel::swi::X;

use crate::messages::BAD_REASON;

/// Where the RAM pool's first sprite lies, past room RISC OS 5's pool keeps
/// beyond its control block.
const RAM_FIRST: u32 = 0x100;
/// The suffix `*IconSprites` tries a name with first: the Wimp's mode's, its
/// pixels square. Outside the desktop a change of mode leaves it.
pub(crate) const SUFFIX: &[u8] = b"22";
/// `OS_SpriteOp`'s merge of a sprite file.
const MERGE: u32 = 11;
/// The first reason naming a sprite in R2; those below name an area's work.
const FIRST_ON_A_SPRITE: u32 = 24;
/// What `Wimp_SpriteOp` 11 leaves in R0, as RISC OS 5's does.
const MERGED: u32 = 13;
/// What `Wimp_SpriteOp` leaves in R1 for the reasons it passes on.
const POOLS: u32 = 1;
/// `OS_File` 5's object type for a file, as an image file has it too.
const IS_FILE: u32 = 1;

/// The reasons `Wimp_SpriteOp` passes on, as RISC OS 5 was recorded passing
/// them; it refuses the rest, which would make, delete, rename or reshape a
/// pool's sprites or send output to one.
const PASSED: u128 = passed(&[
    3, 4, 5, 6, 7, 8, 11, 12, 13, 17, 18, 19, 20, 21, 22, 23, 24, 28, 34, 36, 37, 39, 40, 41, 43,
    48, 49, 50, 51, 52, 53, 55, 56, 59, 62, 65,
]);

const fn passed(reasons: &[u32]) -> u128 {
    let mut bits = 0;
    let mut at = 0;
    while at < reasons.len() {
        bits |= 1 << reasons[at];
        at += 1;
    }
    bits
}

const fn passes(reason: u32) -> bool {
    reason < u128::BITS && PASSED >> reason & 1 != 0
}

/// The RAM pool's sprite area: a block of the RMA and the bytes it holds.
pub(crate) struct Ram {
    pub(crate) area: u32,
    room: u32,
}

impl Ram {
    /// An empty pool, laid out as RISC OS 5 lays its own out.
    pub(crate) fn new(os: &mut Os<'_>) -> Result<Self, Fail> {
        let area = os.rma_claim(RAM_FIRST)?;
        let laid = os
            .fill(area, RAM_FIRST, 0)
            .and_then(|()| os.write_words(area, &[RAM_FIRST, 0, RAM_FIRST, RAM_FIRST]));
        if let Err(fail) = laid {
            os.rma_free(area)?;
            return Err(fail);
        }
        Ok(Self {
            area,
            room: RAM_FIRST,
        })
    }
}

/// `*IconSprites`: the file named merged into the RAM pool, its name with the
/// Wimp's [`SUFFIX`] tried first; whatever stops that, the name as given.
pub(crate) fn icon_sprites(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let name = os
        .command_parameters(regs.r[0])?
        .into_iter()
        .next()
        .unwrap_or_default();
    let mut suffixed = Vec::new();
    if suffixed
        .try_reserve_exact(name.len() + SUFFIX.len())
        .is_err()
    {
        return Err(os.no_memory());
    }
    suffixed.extend_from_slice(&name);
    suffixed.extend_from_slice(SUFFIX);
    match os.with_text(&suffixed, 0, merge) {
        Err(Fail::Error(_)) => os.with_text(&name, 0, merge),
        tried => tried,
    }
}

/// The most bytes of a name `Wimp_Extend` 13 reads: a containment bound.
const NAME_MOST: usize = 1024;

/// `Wimp_Extend` 13: R1's name of a sprite file without its suffix written
/// to R2's buffer of R3 bytes, with the Wimp's [`SUFFIX`] where such a file
/// is found and without it where only that is, R3 then less what it took
/// and R0 nought, as RISC OS 5.30 writes it; FileSwitch's refusal where
/// neither is found. A buffer too short is given nothing: R0 the bytes it
/// needs and R3 less them.
pub(crate) fn suffixed_name(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (name, _) = os.read_until(regs.r[1], NAME_MOST, |b| b < b' ')?;
    let needed = crate::len32(name.len() + SUFFIX.len() + 1);
    let (buffer, room) = (regs.r[2], regs.r[3]);
    regs.r[3] = room.wrapping_sub(needed);
    if room < needed {
        regs.r[0] = needed;
        return Ok(());
    }
    regs.r[0] = 0;
    os.write_bytes(buffer, &name)?;
    os.write_bytes(buffer + crate::len32(name.len()), SUFFIX)?;
    os.write_bytes(buffer + needed - 1, &[0])?;
    if file_size(os, buffer)?.is_some() {
        return Ok(());
    }
    os.write_bytes(buffer + crate::len32(name.len()), &[0; SUFFIX.len()])?;
    if file_size(os, buffer)?.is_some() {
        return Ok(());
    }
    Err(not_found(os, buffer))
}

/// `Wimp_BaseOfSprites`: R0 the ROM pool, R1 the RAM pool.
pub(crate) fn base_of_sprites(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (rom, ram) = crate::with(os, |wimp| (wimp.rom, wimp.ram.area))?;
    regs.r[0] = rom;
    regs.r[1] = ram;
    Ok(())
}

/// `Wimp_SpriteOp`: `OS_SpriteOp`'s reason in R0's low byte, on the sprite
/// R2 names, found in the pool looked in first or else the other, or on the
/// RAM pool itself; then R0 the reason by name, R1 [`POOLS`] and R2 as given. The
/// reasons it does not pass on are refused with every register left, and 11
/// merges a file as `*IconSprites` merges one.
pub(crate) fn sprite_op(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let reason = regs.r[0] & REASON;
    if !passes(reason) {
        return Err(os.own_error(crate::own, BAD_REASON, &[]));
    }
    if reason == MERGE {
        merge(os, regs.r[2])?;
        regs.r[0] = MERGED;
        return Ok(());
    }
    let name = regs.r[2];
    regs.r[1] = POOLS;
    let area = if reason < FIRST_ON_A_SPRITE {
        crate::with(os, |wimp| wimp.ram.area)?
    } else {
        holding(os, name)?
    };
    let mut call = *regs;
    call.r[0] = BY_NAME | reason;
    call.r[1] = area;
    os.perform(X | SPRITE_OP, &mut call)?;
    regs.r[3..].copy_from_slice(&call.r[3..]);
    regs.flags = call.flags;
    regs.r[0] = BY_NAME | reason;
    Ok(())
}

/// The pool a sprite named at `name` is looked for in: the pool configured
/// first where it holds one, otherwise the other, whose own refusal then
/// names none.
pub(crate) fn holding(os: &mut Os<'_>, name: u32) -> Result<u32, Fail> {
    let [first, then] = by_precedence(os)?;
    let mut info = Regs::default();
    info.r[..3].copy_from_slice(&[BY_NAME | READ_INFO, first, name]);
    match os.perform(X | SPRITE_OP, &mut info) {
        Ok(()) => Ok(first),
        Err(Fail::Error(_)) => Ok(then),
        Err(unwind) => Err(unwind),
    }
}

/// The pools in the order they are looked in, as `*Configure
/// WimpSpritePrecedence` sets it.
pub(crate) fn by_precedence(os: &mut Os<'_>) -> Result<[u32; 2], Fail> {
    let (rom, ram) = crate::with(os, |wimp| (wimp.rom, wimp.ram.area))?;
    Ok(if crate::configure::rom_first(os)? {
        [rom, ram]
    } else {
        [ram, rom]
    })
}

/// The sprite file named at `name` merged into the RAM pool, the pool grown
/// by the file's length first and, once merged, cut back to its free space.
fn merge(os: &mut Os<'_>, name: u32) -> Result<(), Fail> {
    let length = file_length(os, name)?;
    let area = crate::with(os, |wimp| wimp.ram.area)?;
    let size = os.read_word(area + block::SIZE)?;
    let Some(grown) = size.checked_add(length) else {
        return Err(os.no_memory());
    };
    let area = room_for(os, grown)?;
    os.write_word(area + block::SIZE, grown)?;
    let mut call = Regs::default();
    call.r[..3].copy_from_slice(&[BY_NAME | MERGE, area, name]);
    os.perform(X | SPRITE_OP, &mut call)?;
    let free = os.read_word(area + block::FREE)?;
    os.write_word(area + block::SIZE, free)
}

/// The length of the file named at `name`; an object holding no file data
/// is not found.
fn file_length(os: &mut Os<'_>, name: u32) -> Result<u32, Fail> {
    match file_size(os, name)? {
        Some(length) => Ok(length),
        None => Err(not_found(os, name)),
    }
}

/// The length of the file named at `name`, none where it names no file.
fn file_size(os: &mut Os<'_>, name: u32) -> Result<Option<u32>, Fail> {
    let mut info = Regs::default();
    info.r[..2].copy_from_slice(&[file::READ_INFO, name]);
    os.perform(X | FILE, &mut info)?;
    Ok((info.r[0] & IS_FILE != 0).then_some(info.r[4]))
}

/// FileSwitch's refusal of the name at `name` as naming nothing.
fn not_found(os: &mut Os<'_>, name: u32) -> Fail {
    let mut missing = Regs::default();
    missing.r[..3].copy_from_slice(&[file::MAKE_ERROR, name, 0]);
    match os.perform(X | FILE, &mut missing) {
        Err(refusal) => refusal,
        Ok(()) => os.no_memory(),
    }
}

/// The RAM pool's area where its block holds `bytes`, moved to a larger
/// block, what it holds up to its free space copied, where it does not.
fn room_for(os: &mut Os<'_>, bytes: u32) -> Result<u32, Fail> {
    let (area, room) = crate::with(os, |wimp| (wimp.ram.area, wimp.ram.room))?;
    if bytes <= room {
        return Ok(area);
    }
    let free = os.read_word(area + block::FREE)?.min(room);
    let moved = os.rma_claim(bytes)?;
    if let Err(fail) = os.copy_bytes(area, moved, free) {
        os.rma_free(moved)?;
        return Err(fail);
    }
    os.rma_free(area)?;
    crate::with(os, |wimp| {
        wimp.ram = Ram {
            area: moved,
            room: bytes,
        };
    })?;
    Ok(moved)
}
