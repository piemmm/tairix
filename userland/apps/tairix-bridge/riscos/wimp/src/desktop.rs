//! Desktop (`plans/RISCOS-EMULATOR.md` §9.1): `*Desktop`, which on RISC OS
//! starts the desktop and the tasks it is given. The TAIRiX desktop is
//! always there, so it starts only those: its command, or each line of the
//! file `-File` names, in order, each as `*Filer_Run` starts one.

use alloc::vec::Vec;

use tairix_riscos_kernel::module::{Builtin, Command};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::FIND;
use tairix_riscos_kernel::swi::X;

use crate::template::{read_file, OPEN_TO_READ};

/// The most bytes of a desktop file read: a containment bound on what one
/// `*Desktop` holds while it starts its lines.
const FILE_MOST: usize = 64 << 10;
/// The bytes read from the file at once.
const READ_AT_ONCE: usize = 1024;
/// The switch naming a desktop file.
const FILE_SWITCH: &[u8] = b"-file";

/// The Desktop.
pub(crate) static DESKTOP: Builtin = Builtin {
    title: "Desktop",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[Command::new(
        "Desktop",
        (0, 255),
        "*Desktop starts the tasks it is given in the desktop: its command, or each line of the file -File names, in order.",
        Some("Syntax: *Desktop [<command> | -File <filename>]"),
        desktop,
    )],
    init: None,
    finalise: None,
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

/// `*Desktop`: R0's tail started.
fn desktop(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = os.read_text(regs.r[0], crate::start::COMMAND_MOST)?;
    let tail = tail.trim_ascii();
    let named = tail
        .get(..FILE_SWITCH.len())
        .filter(|switch| switch.eq_ignore_ascii_case(FILE_SWITCH))
        .map(|_| tail[FILE_SWITCH.len()..].trim_ascii());
    let Some(file) = named else {
        return if tail.is_empty() {
            Ok(())
        } else {
            start(os, tail)
        };
    };
    let text = whole(os, file)?;
    for line in text.split(|&b| b < b' ') {
        let line = line.trim_ascii();
        if !line.is_empty() && !line.starts_with(b"|") {
            start(os, line)?;
        }
    }
    Ok(())
}

/// `line` started in a context of its own, the Wimp's next slot its
/// program's.
fn start(os: &mut Os<'_>, line: &[u8]) -> Result<(), Fail> {
    let slot = crate::with(os, |wimp| wimp.next)?;
    os.ask_start(line, slot, false)?;
    Ok(())
}

/// The file `name`'s bytes: refused as too long past [`FILE_MOST`].
fn whole(os: &mut Os<'_>, name: &[u8]) -> Result<Vec<u8>, Fail> {
    let handle = os.with_text(name, 0, |os, at| {
        let mut find = Regs::default();
        find.r[..2].copy_from_slice(&[OPEN_TO_READ, at]);
        os.perform(X | FIND, &mut find)?;
        Ok(find.r[0])
    })?;
    let read = read_all(os, handle);
    let mut close = Regs::default();
    close.r[1] = handle;
    let closed = os.perform(X | FIND, &mut close);
    let text = read?;
    closed.map(|()| text)
}

fn read_all(os: &mut Os<'_>, handle: u32) -> Result<Vec<u8>, Fail> {
    let mut text = Vec::new();
    let mut chunk = [0; READ_AT_ONCE];
    loop {
        let got = read_file(os, handle, crate::len32(text.len()), &mut chunk)?;
        if got == 0 {
            return Ok(text);
        }
        if text.len() + got > FILE_MOST {
            return Err(os.buffer_overflow());
        }
        if text.try_reserve(got).is_err() {
            return Err(os.no_memory());
        }
        text.extend_from_slice(&chunk[..got]);
    }
}
