//! The Window Manager's commands beyond the sprite pools' and the slot's
//! (`plans/RISCOS-EMULATOR.md` §9.1), each taking the syntax RISC OS 5.30's
//! takes. `*WimpTask` starts a task as `Wimp_StartTask` does, `*WimpMode`
//! asks for a mode as `Wimp_SetMode` does, `*WimpPalette` sets the colours
//! a palette file gives, `*WimpKillSprite` takes a sprite out of the RAM
//! pool, and `*WimpWriteDir` sets the direction `Wimp_ReadSysInfo` 4 gives.
//! `*ToolSprites` and `*WimpVisualFlags` change how RISC OS draws its
//! furniture, which the TAIRiX desktop draws its own way: what they are
//! given is checked, and nothing else changes.

use alloc::vec::Vec;

use tairix_riscos_kernel::error::BAD_PARAMETERS;
use tairix_riscos_kernel::filing::fs::kind::NOT_FOUND;
use tairix_riscos_kernel::module::Command;
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::file::{LOAD, MAKE_ERROR, READ_INFO};
use tairix_riscos_kernel::swi::os::read_unsigned::{DECIMAL, TERMINATED};
use tairix_riscos_kernel::swi::os::{FILE, READ_UNSIGNED, SCREEN_MODE, SPRITE_OP};
use tairix_riscos_kernel::swi::X;

use crate::messages::{BAD_PALETTE_FILE, BAD_PALETTE_TYPE};

/// The commands.
pub(crate) const COMMANDS: [Command; 7] = [
    Command::new(
        "ToolSprites",
        (0, 1),
        "*ToolSprites takes a sprite file of window furniture, or none for the default: the TAIRiX desktop draws its own.",
        Some("Syntax: *ToolSprites [<filename>]"),
        tool_sprites,
    ),
    Command::new(
        "WimpMode",
        (1, 255),
        "*WimpMode changes the desktop's screen mode, by number or by a mode string, leaving the one configured.",
        Some("Syntax: *WimpMode <number> | <specifier string>"),
        wimp_mode,
    ),
    Command::new(
        "WimpPalette",
        (1, 1),
        "*WimpPalette sets the desktop's colours from a palette file.",
        Some("Syntax: *WimpPalette <filename>"),
        wimp_palette,
    ),
    Command::new(
        "WimpTask",
        (1, 255),
        "*WimpTask starts a command as a task of its own.",
        Some("Syntax: *WimpTask <*command>"),
        wimp_task,
    ),
    Command::new(
        "WimpWriteDir",
        (1, 1),
        "*WimpWriteDir sets the direction writable icons are written in: 0 the territory's, 1 the opposite.",
        Some("Syntax: *WimpWriteDir 0|1"),
        wimp_write_dir,
    ),
    Command::new(
        "WimpKillSprite",
        (1, 1),
        "*WimpKillSprite takes a sprite out of the Window Manager's RAM sprite pool.",
        Some("Syntax: *WimpKillSprite <spritename>"),
        wimp_kill_sprite,
    ),
    Command::new(
        "WimpVisualFlags",
        (0, 255),
        "*WimpVisualFlags takes how RISC OS draws its borders, menus and icons; the TAIRiX desktop draws its own.",
        Some("Syntax: *WimpVisualFlags <options>"),
        wimp_visual_flags,
    ),
];

/// `*WimpVisualFlags`' options, as RISC OS 5.30's take them.
const VISUAL_KEYS: &[u8] = b"3DWindowBorders/S,TexturedMenus/S,UseAlternateMenuBg/S,RemoveIconBoxes/S,NoIconBoxesInTransWindows/S,Fully3DIconBar/S,FontBlending/S,WindowOutlineOver/S,NoIconBarBorder/S,All/S,WindowBorderFaceColour/K/E,WindowBorderOppColour/K/E,MenuBorderFaceColour/K/E,MenuBorderOppColour/K/E,ButtonBorderFaceColour/K/E,ButtonBorderShallowColour/K/E,ButtonBorderOppColour/K/E,ButtonColour/K/E,ButtonWellColour/K/E,ButtonHighlightColour/K/E,WindowOutlineColour/K/E\0";
const ARGS_ROOM: u32 = 512;
/// A palette file's colours: each `VDU 19`, the colour, the kind of colour
/// and its red, green and blue.
const PALETTE_ENTRIES: usize = 20;
const VDU_PALETTE: u8 = 19;
const ENTRY: usize = 6;
/// The kinds of colour a palette file's entries set: the Wimp's, the
/// border's, the pointer's.
const LOGICAL: u8 = 16;
const BORDER: u8 = 24;
const POINTER: u8 = 25;
/// `OS_SpriteOp` 25 by name: a sprite deleted.
const DELETE_SPRITE: u32 = 256 + 25;
/// `OS_ScreenMode` 13: a mode string made a selector.
const SELECTOR_OF_STRING: u32 = 13;
const SELECTOR_ROOM: u32 = 64;

/// The text at R0's tail, to its end.
fn tail(os: &mut Os<'_>, regs: &Regs) -> Result<Vec<u8>, Fail> {
    Ok(os.read_until(regs.r[0], 256, |b| b < b' ')?.0)
}

/// FileSwitch's refusal of `name` where it names no file, as `OS_File` 19
/// gives it; `name`'s length where it names one.
fn file_length(os: &mut Os<'_>, name: u32) -> Result<u32, Fail> {
    let mut read = Regs::default();
    read.r[..2].copy_from_slice(&[READ_INFO, name]);
    os.perform(X | FILE, &mut read)?;
    if read.r[0] == NOT_FOUND {
        let mut refusal = Regs::default();
        refusal.r[..3].copy_from_slice(&[MAKE_ERROR, name, NOT_FOUND]);
        os.perform(X | FILE, &mut refusal)?;
    }
    Ok(read.r[4])
}

fn tool_sprites(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if tail(os, regs)?.is_empty() {
        return Ok(());
    }
    file_length(os, regs.r[0]).map(drop)
}

fn wimp_visual_flags(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    os.with_read_args(VISUAL_KEYS, regs.r[0], ARGS_ROOM, |_, _, _| Ok(()))
}

fn wimp_task(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut start = Regs::default();
    start.r[0] = regs.r[0];
    crate::start::start_task(os, &mut start)
}

fn wimp_kill_sprite(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let ram = crate::with(os, |wimp| wimp.ram.area)?;
    let mut delete = Regs::default();
    delete.r[..3].copy_from_slice(&[DELETE_SPRITE, ram, regs.r[0]]);
    os.perform(X | SPRITE_OP, &mut delete)
}

/// `*WimpWriteDir`: 0 the territory's direction, 1 the opposite; any other
/// number changes nothing, as RISC OS 5.30's takes one.
fn wimp_write_dir(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut read = Regs::default();
    read.r[..2].copy_from_slice(&[DECIMAL, regs.r[0]]);
    os.perform(X | READ_UNSIGNED, &mut read)?;
    if let Some(reversed) = match read.r[2] {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    } {
        crate::with(os, |wimp| wimp.reversed = reversed)?;
    }
    Ok(())
}

/// `*WimpMode`: the mode a number or a mode string names asked of
/// `Wimp_SetMode`.
fn wimp_mode(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut number = Regs::default();
    number.r[..2].copy_from_slice(&[TERMINATED | DECIMAL, regs.r[0]]);
    if os.perform(X | READ_UNSIGNED, &mut number).is_ok() {
        let mut asked = Regs::default();
        asked.r[0] = number.r[2];
        return crate::mode::set_mode(os, &mut asked);
    }
    os.with_rma_block(SELECTOR_ROOM, |os, selector| {
        let mut conversion = Regs::default();
        conversion.r[..4].copy_from_slice(&[
            SELECTOR_OF_STRING,
            regs.r[0],
            selector,
            SELECTOR_ROOM,
        ]);
        if os.perform(X | SCREEN_MODE, &mut conversion).is_err() {
            return Err(os.error(BAD_PARAMETERS));
        }
        let mut asked = Regs::default();
        asked.r[0] = selector;
        crate::mode::set_mode(os, &mut asked)
    })
}

/// `*WimpPalette`: the colours the file R0's tail names gives set as
/// `Wimp_SetPalette` sets them. A palette file is the twenty `VDU 19`s that
/// set the Wimp's sixteen colours, the border's and the pointer's three.
fn wimp_palette(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let name = regs.r[0];
    let length = file_length(os, name)?;
    if length as usize != PALETTE_ENTRIES * ENTRY {
        return Err(os.own_error(crate::own, BAD_PALETTE_TYPE, &[]));
    }
    let mut bytes = [0; PALETTE_ENTRIES * ENTRY];
    os.with_rma_block(length, |os, at| {
        let mut load = Regs::default();
        load.r[..4].copy_from_slice(&[LOAD, name, at, 0]);
        os.perform(X | FILE, &mut load)?;
        os.read_bytes(at, &mut bytes)
    })?;
    let mut words = [0; PALETTE_ENTRIES];
    for (n, (word, entry)) in words
        .iter_mut()
        .zip(bytes.as_chunks::<ENTRY>().0)
        .enumerate()
    {
        let kinds: &[u8] = match n {
            0..16 => &[LOGICAL],
            16 => &[LOGICAL, BORDER],
            _ => &[LOGICAL, POINTER],
        };
        if entry[0] != VDU_PALETTE || !kinds.contains(&entry[2]) {
            return Err(os.own_error(crate::own, BAD_PALETTE_FILE, &[]));
        }
        *word = u32::from_le_bytes([0, entry[3], entry[4], entry[5]]);
    }
    os.with_rma_block(len32(PALETTE_ENTRIES * 4), |os, block| {
        os.write_words(block, &words)?;
        let mut set = Regs::default();
        set.r[1] = block;
        crate::colour::set_palette(os, &mut set)
    })
}
