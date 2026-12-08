//! `FilerSWIs` (`plans/RISCOS-EMULATOR.md` §9.2): the `FilerAction_` SWIs a
//! task hands a `Filer_Action` task its work through, each sent as RISC OS
//! 5.30's sends it, from the caller to R0's task, nought for every task. A
//! selection's leaves are kept, one keeping for every task, until a leaf
//! would not fit the message they go in, or the operation starts; a name,
//! leaf or operation no message holds is refused, where RISC OS 5.30's
//! overruns its buffer.

use alloc::vec::Vec;
use tairix_riscos_kernel::desktop::wimp::reason::USER_MESSAGE;

use tairix_riscos_kernel::desktop::message::HEADER;
use tairix_riscos_kernel::error::BUFFER_OVERFLOW;
use tairix_riscos_kernel::module::{Builtin, Swis, SWI_OUT_OF_RANGE};
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs};
use tairix_riscos_kernel::swi::{chunk, wimp, X};

use crate::fileraction::message::{
    ACTION, ADD_SELECTION, INFO_MOST, SELECTION_DIRECTORY, TEXT_MOST,
};

/// `FilerSWIs`.
pub static FILER_SWIS: Builtin = Builtin {
    title: "FilerSWIs",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::FILER_ACTION,
        prefix: "FilerAction",
        names: &[
            "SendSelectedDirectory",
            "SendSelectedFile",
            "SendStartOperation",
        ],
        handler: perform,
    }),
    services: None,
    commands: &[],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

/// The leaves kept for the next selection message, space-separated.
struct Selection {
    leaves: Vec<u8>,
}

fn init(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.hold_extension(Selection { leaves: Vec::new() })
}

#[expect(clippy::unnecessary_wraps, reason = "a module entry's signature")]
fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.release_extension::<Selection>();
    Ok(())
}

fn selection<'a>(os: &'a mut Os<'_>) -> Option<&'a mut Vec<u8>> {
    os.extension::<Selection>()
        .map(|selection| &mut selection.leaves)
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        0 => {
            let name = text(os, regs.r[1])?;
            send(os, regs.r[0], SELECTION_DIRECTORY, &[&name, &[0]])
        }
        1 => add_leaf(os, regs.r[0], regs.r[1]),
        2 => start_operation(os, regs),
        _ => Err(os.error_with(SWI_OUT_OF_RANGE, &[FILER_SWIS.title.as_bytes()])),
    }
}

/// The text at `at`, to its terminator: refused where no message holds it.
fn text(os: &mut Os<'_>, at: u32) -> Result<Vec<u8>, Fail> {
    let (text, ended) = os.read_until(at, TEXT_MOST, |b| b < b' ')?;
    if ended {
        Ok(text)
    } else {
        Err(os.error(BUFFER_OVERFLOW))
    }
}

/// `FilerAction_SendSelectedFile`: the leaf at `leaf` kept, the leaves kept
/// before it sent to `task` first where it would not fit with them.
fn add_leaf(os: &mut Os<'_>, task: u32, leaf: u32) -> Result<(), Fail> {
    let leaf = text(os, leaf)?;
    let kept = selection(os).map_or(0, |leaves| leaves.len());
    if kept != 0 && kept + 1 + leaf.len() > TEXT_MOST {
        send_selection(os, task)?;
    }
    let Some(leaves) = selection(os) else {
        return Err(os.no_memory());
    };
    let gap = usize::from(!leaves.is_empty());
    if leaves.try_reserve(gap + leaf.len()).is_err() {
        return Err(os.no_memory());
    }
    if gap != 0 {
        leaves.push(b' ');
    }
    leaves.extend_from_slice(&leaf);
    Ok(())
}

/// The leaves kept sent to `task`, then let go.
fn send_selection(os: &mut Os<'_>, task: u32) -> Result<(), Fail> {
    let leaves = selection(os).map(core::mem::take).unwrap_or_default();
    let sent = send(os, task, ADD_SELECTION, &[&leaves, &[0]]);
    if sent.is_err() {
        if let Some(kept) = selection(os) {
            *kept = leaves;
        }
    }
    sent
}

/// `FilerAction_SendStartOperation`: the leaves kept, then R1's operation
/// with R2's options and R4 bytes at R3, sent to R0's task.
fn start_operation(os: &mut Os<'_>, regs: &Regs) -> Result<(), Fail> {
    let length = regs.r[4] as usize;
    if length > INFO_MOST {
        return Err(os.error(BUFFER_OVERFLOW));
    }
    let mut info = Vec::new();
    if info.try_reserve_exact(length).is_err() {
        return Err(os.no_memory());
    }
    info.resize(length, 0);
    os.read_bytes(regs.r[3], &mut info)?;
    send_selection(os, regs.r[0])?;
    send(
        os,
        regs.r[0],
        ACTION,
        &[&regs.r[1].to_le_bytes(), &regs.r[2].to_le_bytes(), &info],
    )
}

/// A message of `action` carrying `parts`, sent from the caller to `task`.
fn send(os: &mut Os<'_>, task: u32, action: u32, parts: &[&[u8]]) -> Result<(), Fail> {
    let carried: usize = parts.iter().map(|part| part.len()).sum();
    let size = len32((HEADER + carried).next_multiple_of(4));
    os.with_rma_block(size, |os, block| {
        os.write_words(block, &[size, 0, 0, 0, action])?;
        let mut at = block + len32(HEADER);
        for part in parts {
            os.write_bytes(at, part)?;
            at += len32(part.len());
        }
        os.write_bytes(at, &[0; 3][..(block + size - at) as usize])?;
        let mut regs = Regs::default();
        regs.r[..3].copy_from_slice(&[USER_MESSAGE, block, task]);
        os.perform(X | wimp::SEND_MESSAGE, &mut regs)
    })
}
