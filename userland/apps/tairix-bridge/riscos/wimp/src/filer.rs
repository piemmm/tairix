//! The Filer's messages (`plans/RISCOS-EMULATOR.md` §9.2). The Filer is a
//! module with no task, the bridge to TAIRiX's file manager, so the Wimp has
//! it act on what RISC OS 5.30's Filer takes from its poll: a broadcast
//! `Message_FilerOpenDir` or `Message_FilerOpenDirAt` runs the Filer's own
//! `*Filer_OpenDir` in a context of its own, which every task is still given
//! and none sees acknowledged. `Message_FilerCloseDir` closes nothing, the
//! file manager's windows being the user's.

use alloc::vec::Vec;

use tairix_riscos_kernel::os::{Fail, Os};
use tairix_riscos_kernel::start::StartId;

use crate::message::{word_at, ACTION_AT, RECORDED, USER_MESSAGE};

const OPEN_DIR: u32 = 0x400;
const OPEN_DIR_AT: u32 = 0x402;
/// Where each holds its directory's name: `Message_FilerOpenDirAt` after
/// the place, size and display the file manager chooses for itself.
const OPEN_DIR_NAME_AT: usize = 28;
const OPEN_DIR_AT_NAME_AT: usize = 45;
/// The command, `%` so that no alias stands in for it, its name quoted as
/// `OS_ReadArgs` reads one back.
const SHOW: &[u8] = b"%Filer_OpenDir \"";
const QUOTE: u8 = b'"';

/// The Filer asked to act on the message `block` sent with `reason` to R2's
/// `to`: the start that runs its command, none for a message it does not
/// take.
///
/// # Errors
///
/// No memory for the command or its start.
pub(crate) fn acts_on(
    os: &mut Os<'_>,
    reason: u32,
    to: u32,
    block: &[u8],
) -> Result<Option<StartId>, Fail> {
    let Some(name) = shown(reason, to, block) else {
        return Ok(None);
    };
    let Some(line) = command(name) else {
        return Err(os.no_memory());
    };
    os.ask_start(&line, 0, false).map(Some)
}

/// The directory a message sent with `reason` to `to` asks the Filer to
/// show, as `block` holds it up to a control character.
fn shown(reason: u32, to: u32, block: &[u8]) -> Option<&[u8]> {
    if to != 0 || !matches!(reason, USER_MESSAGE | RECORDED) {
        return None;
    }
    let at = match word_at(block, ACTION_AT) {
        OPEN_DIR => OPEN_DIR_NAME_AT,
        OPEN_DIR_AT => OPEN_DIR_AT_NAME_AT,
        _ => return None,
    };
    let name = block.get(at..).unwrap_or_default();
    let end = name.iter().position(|&b| b < b' ').unwrap_or(name.len());
    Some(&name[..end])
}

/// The command that shows `name`, each quote in it doubled: none where
/// there is no memory for it.
fn command(name: &[u8]) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    line.try_reserve_exact(SHOW.len() + 2 * name.len() + 1)
        .ok()?;
    line.extend_from_slice(SHOW);
    for &b in name {
        line.push(b);
        if b == QUOTE {
            line.push(QUOTE);
        }
    }
    line.push(QUOTE);
    Some(line)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn message(action: u32, name_at: usize, name: &[u8]) -> Vec<u8> {
        let mut block = vec![0; name_at];
        block[ACTION_AT..ACTION_AT + 4].copy_from_slice(&action.to_le_bytes());
        block.extend_from_slice(name);
        block.push(b'\r');
        block
    }

    #[test]
    fn the_filer_shows_what_either_message_broadcast_names_to_its_terminator() {
        let open = message(OPEN_DIR, OPEN_DIR_NAME_AT, b"HostFS::HostFS.$.A");
        assert_eq!(
            shown(USER_MESSAGE, 0, &open),
            Some(&b"HostFS::HostFS.$.A"[..])
        );
        assert_eq!(shown(RECORDED, 0, &open), Some(&b"HostFS::HostFS.$.A"[..]));
        let at = message(OPEN_DIR_AT, OPEN_DIR_AT_NAME_AT, b"$.D");
        assert_eq!(shown(USER_MESSAGE, 0, &at), Some(&b"$.D"[..]));
    }

    #[test]
    fn the_filer_takes_neither_message_sent_a_task_nor_any_other_message() {
        let open = message(OPEN_DIR, OPEN_DIR_NAME_AT, b"$");
        assert_eq!(shown(USER_MESSAGE, 0x2000_0001, &open), None);
        assert_eq!(shown(USER_MESSAGE, u32::MAX, &open), None);
        assert_eq!(shown(19, 0, &open), None, "an acknowledgement");
        let close = message(0x401, OPEN_DIR_NAME_AT, b"$");
        assert_eq!(shown(USER_MESSAGE, 0, &close), None);
    }

    #[test]
    fn a_name_runs_to_the_message_s_end_where_nothing_ends_it_sooner() {
        let mut open = message(OPEN_DIR, OPEN_DIR_NAME_AT, b"$.A");
        open.pop();
        assert_eq!(shown(USER_MESSAGE, 0, &open), Some(&b"$.A"[..]));
        let short = message(OPEN_DIR_AT, OPEN_DIR_NAME_AT, b"");
        assert_eq!(
            shown(USER_MESSAGE, 0, &short[..OPEN_DIR_NAME_AT]),
            Some(&b""[..])
        );
    }

    #[test]
    fn the_command_quotes_its_name_so_that_os_readargs_reads_it_back_whole() {
        assert_eq!(
            command(b"-HostFS-$.A b"),
            Some(b"%Filer_OpenDir \"-HostFS-$.A b\"".to_vec())
        );
        assert_eq!(
            command(b"a\"b"),
            Some(b"%Filer_OpenDir \"a\"\"b\"".to_vec())
        );
    }
}
