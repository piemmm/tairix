//! The Filer, `RAMFSFiler` and `ResourceFiler` (`plans/RISCOS-EMULATOR.md`
//! §9.2), bridged: the desktop's filer is TAIRiX's file manager. Each command
//! takes the syntax RISC OS 5.30's takes and refuses what it refuses.
//! `*Filer_OpenDir` shows a directory of the session's discs in the file
//! manager, one it cannot show said in a box from the Filer, as RISC OS
//! 5.30's Filer says one it cannot read; `*Filer_CloseDir` closes nothing,
//! the file manager's windows being the user's. `*Filer_Run` starts what it
//! names in a context of its own once the command has returned, as RISC OS's
//! Filer starts it from its own poll; `*Filer_Boot` boots an application as
//! the Filer boots one it first sees. The display preferences are taken and
//! change nothing outside the session, and the `Desktop_` commands are
//! refused: the TAIRiX desktop started each.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::error_box::{Category, ErrorBox, MESSAGE_MOST};
use tairix_riscos_kernel::error::{Error, BAD_PARAMETERS, BUFFER_OVERFLOW};
use tairix_riscos_kernel::filing::filetype::TEXT;
use tairix_riscos_kernel::filing::fs::kind::{DIRECTORY, FILE, IMAGE, NOT_FOUND};
use tairix_riscos_kernel::module::{Builtin, Command, Resource};
use tairix_riscos_kernel::msgtrans::{Own, OwnFile};
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs, World};
use tairix_riscos_kernel::swi::os::file::MAKE_ERROR;
use tairix_riscos_kernel::swi::os::fs_control::CANONICALISE;
use tairix_riscos_kernel::swi::os::{FILE as OS_FILE, FS_CONTROL};
use tairix_riscos_kernel::swi::{wimp, X};

use crate::fileswitch::name::NAME_MOST;

/// The Filer family's messages, in TAIRiX Bridge's own words.
const MESSAGES: &[u8] = include_bytes!("../resources/Filer/Messages");
const MESSAGES_FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.Filer.Messages\0");

/// A directory on a disc the desktop does not hold, `%0` its name.
const UNSHOWN: &str = "Unshown";
/// A module's task asked to start other than by `*Desktop`, `%0` its title:
/// numbered nought, as RISC OS 5.30 numbers it.
pub(crate) const DESKTOP_STARTS: Error = Error {
    number: 0,
    token: "DesktopStarts",
};

const OPEN_DIR_SYNTAX: &str =
    "Syntax: *Filer_OpenDir <directory> [<x> <y> [<width> <height>]] [<switches>]";
const RUN_SYNTAX: &str = "Syntax: *Filer_Run [-Shift|-NoShift] <object>";
const TRUNCATION_SYNTAX: &str = "Syntax: *Filer_Truncation [-LargeIconDisplay <OS units>] [-SmallIconDisplay <OS units>] [-FullInfoDisplay <OS units>]";
const OPTIONS_SYNTAX: &str = "Syntax: *Filer_Options [<switches>]";
const LAYOUT_SYNTAX: &str = "Syntax: *Filer_Layout [-LargeIcons|-SmallIcons|-FullInfo] [-SortByName|-SortByType|-SortBySize|-SortByDate] [-ReverseSort]";
const DCLICK_SYNTAX: &str = "Syntax: *Filer_DClickHold <centiseconds>";
const VISIBILITY_SYNTAX: &str = "Syntax: *Filer_Visibility [-IncludeOS|-ExcludeOS]";

/// Each command's `OS_ReadArgs` template, as RISC OS 5.30's were seen to
/// take their switches, a name's first letter its abbreviation.
const OPEN_DIR_KEYS: &[u8] = b"dir/A,x,y,width,height,LargeIcons=li/S,SmallIcons=si/S,FullInfo=fi/S,SortByName=sn/S,SortByType=st/S,SortBySize=ss/S,SortByDate=sd/S,ReverseSort=rs/S\0";
const RUN_KEYS: &[u8] = b"Shift/S,NoShift/S,object/A\0";
const TRUNCATION_KEYS: &[u8] = b"LargeIconDisplay/K/E,SmallIconDisplay/K/E,FullInfoDisplay/K/E\0";
const OPTIONS_KEYS: &[u8] = b"ConfirmAll/S,ConfirmDeletes/S,Verbose/S,Force/S,Newer/S,Faster/S\0";
const LAYOUT_KEYS: &[u8] = b"LargeIcons=li/S,SmallIcons=si/S,FullInfo=fi/S,SortByName=sn/S,SortByType=st/S,SortBySize=ss/S,SortByDate=sd/S,ReverseSort=rs/S\0";
const DCLICK_KEYS: &[u8] = b"time/A/E\0";
const VISIBILITY_KEYS: &[u8] = b"IncludeOS/S,ExcludeOS/S\0";
/// The block `OS_ReadArgs` fills: a word for each key and what they point
/// at, a command line's worth.
pub(crate) const ARGS_ROOM: u32 = 1024;
/// Where `OPEN_DIR_KEYS` puts its directory, and `RUN_KEYS` its object.
const OPEN_DIR_AT: u32 = 0;
const RUN_OBJECT_AT: u32 = 8;

/// The command that runs a file as its type says, or an application as its
/// `!Run` does.
const RUN: &[u8] = b"Run ";
const ICON_SPRITES: &[u8] = b"IconSprites ";
const OK: &[u8] = b"OK";
const FILER_TITLE: &str = "Filer";

/// The Filer.
pub static FILER: Builtin = Builtin {
    title: FILER_TITLE,
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[
        Command::new(
            "Filer_OpenDir",
            (1, 255),
            "*Filer_OpenDir shows a directory on one of the session's discs in the desktop's file manager; the place, size and display it names are the file manager's to choose.",
            Some(OPEN_DIR_SYNTAX),
            open_dir,
        ),
        Command::new(
            "Filer_CloseDir",
            (1, 1),
            "*Filer_CloseDir closes nothing: the desktop's file manager windows are the user's to close.",
            Some("Syntax: *Filer_CloseDir <directory>"),
            close_dir,
        ),
        Command::new(
            "Filer_Run",
            (1, 2),
            "*Filer_Run runs what it names as a double-click in a directory display does, as a task of its own, once the command has returned.",
            Some(RUN_SYNTAX),
            run,
        ),
        Command::new(
            "Filer_Boot",
            (1, 1),
            "*Filer_Boot boots an application as the desktop does when it first sees it: its !Boot run or, where it has none, its !Sprites merged into the Window Manager's sprites.",
            Some("Syntax: *Filer_Boot <application>"),
            boot,
        ),
        Command::new(
            "Filer_Truncation",
            (1, 6),
            "*Filer_Truncation takes the widths at which RISC OS's directory displays cut names short; the desktop's file manager keeps its own.",
            Some(TRUNCATION_SYNTAX),
            truncation,
        ),
        Command::new(
            "Filer_Options",
            (0, 6),
            "*Filer_Options takes how RISC OS's file actions ask and report; the desktop's file manager keeps its own.",
            Some(OPTIONS_SYNTAX),
            options,
        ),
        Command::new(
            "Filer_Layout",
            (1, 8),
            "*Filer_Layout takes how RISC OS's directory displays show and sort what they hold; the desktop's file manager keeps its own.",
            Some(LAYOUT_SYNTAX),
            layout,
        ),
        Command::new(
            "Filer_DClickHold",
            (1, 1),
            "*Filer_DClickHold takes how long RISC OS's directory displays wait before a double-click opens what it names; the desktop keeps its own.",
            Some(DCLICK_SYNTAX),
            dclick_hold,
        ),
        Command::new(
            "Filer_Visibility",
            (0, 2),
            "*Filer_Visibility takes whether RISC OS's directory displays show the files RISC OS itself keeps; the desktop's file manager keeps its own.",
            Some(VISIBILITY_SYNTAX),
            visibility,
        ),
        Command::new(
            "Desktop_Filer",
            (0, 0),
            "*Desktop_Filer is how *Desktop starts the Filer's task: the desktop's file manager is TAIRiX's, so it is refused.",
            Some("Syntax: *Desktop_Filer"),
            desktop_filer,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[Resource {
        name: "Resources.Filer.Messages",
        file_type: TEXT,
        data: MESSAGES,
    }],
    code: None,
};

/// `RAMFSFiler`, whose disc the desktop does not show.
pub static RAMFS_FILER: Builtin = Builtin {
    title: "RAMFSFiler",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[Command::new(
        "Desktop_RAMFSFiler",
        (0, 0),
        "*Desktop_RAMFSFiler is how *Desktop starts RAMFSFiler's task: the desktop does not show the session's RAM disc, so it is refused.",
        Some("Syntax: *Desktop_RAMFSFiler"),
        desktop_ramfs_filer,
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

/// `ResourceFiler`, whose files the desktop does not show.
pub static RESOURCE_FILER: Builtin = Builtin {
    title: "ResourceFiler",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[Command::new(
        "Desktop_ResourceFiler",
        (0, 0),
        "*Desktop_ResourceFiler is how *Desktop starts ResourceFiler's task: the desktop does not show the session's resources, so it is refused.",
        Some("Syntax: *Desktop_ResourceFiler"),
        desktop_resource_filer,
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

/// What the Filer holds while it is active: its messages, opened.
struct Filer {
    own: Own,
    workspace: u32,
}

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Filer>().map(|filer| &mut filer.own)
}

fn init(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let workspace = os.rma_claim(MESSAGES_FILE.room())?;
    let held = MESSAGES_FILE
        .place(os, workspace)
        .and_then(|own| os.hold_extension(Filer { own, workspace }));
    if let Err(failure) = held {
        os.rma_free(workspace)?;
        return Err(failure);
    }
    Ok(())
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.close_own(own)?;
    let workspace = os.extension::<Filer>().map(|filer| filer.workspace);
    os.release_extension::<Filer>();
    match workspace {
        Some(workspace) => os.rma_free(workspace),
        None => Ok(()),
    }
}

/// The parameters at `tail` read against `keys`, `work` given the block they
/// fill: `OS_ReadArgs`' own refusal is the command's `syntax`, an
/// expression's error its own; so is a line an unknown switch begins, which
/// `OS_ReadArgs` stops at without one.
fn read<T>(
    os: &mut Os<'_>,
    keys: &[u8],
    tail: u32,
    syntax: &str,
    work: impl FnOnce(&mut Os<'_>, u32) -> Result<T, Fail>,
) -> Result<T, Fail> {
    let mut read = false;
    let done = os.with_read_args(keys, tail, ARGS_ROOM, |os, block, end| {
        read = true;
        if end < tail {
            return Err(os.syntax_failure(syntax));
        }
        work(os, block)
    });
    // OS_ReadArgs's own refusals are the command's syntax error; anything
    // else, such as an expression's error or no room, stands as it is.
    match done {
        Err(Fail::Error(block)) if !read => {
            let number = os.read_word(block)?;
            if [BAD_PARAMETERS.number, BUFFER_OVERFLOW.number].contains(&number) {
                Err(os.syntax_failure(syntax))
            } else {
                Err(Fail::Error(block))
            }
        }
        done => done,
    }
}

/// The string `OS_ReadArgs` left for the key at `at` in `block`, none where
/// it was not given.
pub(crate) fn given(os: &mut Os<'_>, block: u32, at: u32) -> Result<Option<Vec<u8>>, Fail> {
    let text = os.read_word(block + at)?;
    if text == 0 {
        return Ok(None);
    }
    let (name, _) = os.read_until(text, NAME_MOST, |b| b == 0)?;
    Ok(Some(name))
}

/// `*Filer_OpenDir`: the directory R0's tail names shown in the desktop's
/// file manager.
fn open_dir(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let dir = read(
        os,
        OPEN_DIR_KEYS,
        regs.r[0],
        OPEN_DIR_SYNTAX,
        |os, block| Ok(given(os, block, OPEN_DIR_AT)?.unwrap_or_default()),
    )?;
    show(os, &dir)
}

/// The directory `name` names shown in the desktop's file manager, as a
/// directory display opens on RISC OS: one missing, a file, or on a disc the
/// desktop does not hold said in a box from the Filer instead.
///
/// # Errors
///
/// The relay's own failure, or no memory for the box.
pub(crate) fn show(os: &mut Os<'_>, name: &[u8]) -> Result<(), Fail> {
    let canonical = match canonical(os, name) {
        Ok(canonical) => canonical,
        Err(Fail::Error(block)) => return unread(os, block),
        Err(unwind) => return Err(unwind),
    };
    let kind = os.object_kind(&canonical)?;
    if kind != DIRECTORY && kind != IMAGE {
        let block = match object_error(os, &canonical, kind) {
            Fail::Error(block) => block,
            unwind @ Fail::Unwind(_) => return Err(unwind),
        };
        return unread(os, block);
    }
    match crate::hostfs::reveal(os, &canonical) {
        Ok(true) => Ok(()),
        Ok(false) => {
            let message = os.own_text(own, UNSHOWN, &[&canonical])?;
            said(os, message)
        }
        Err(Fail::Error(block)) => unread(os, block),
        Err(unwind) => Err(unwind),
    }
}

/// The error at `block`, which kept a directory from being shown, said in a
/// box as RISC OS 5.30's Filer says it.
fn unread(os: &mut Os<'_>, block: u32) -> Result<(), Fail> {
    let (_, why) = os.read_error(block)?;
    said(os, why)
}

/// `message` said in a box from the Filer, held until it is answered.
fn said(os: &mut Os<'_>, mut message: Vec<u8>) -> Result<(), Fail> {
    message.truncate(MESSAGE_MOST);
    let (Some(task), Some(label)) = (
        tairix_util::fallible::copied(FILER_TITLE.as_bytes()),
        tairix_util::fallible::copied(OK),
    ) else {
        return Err(os.no_memory());
    };
    let mut buttons = Vec::new();
    if buttons.try_reserve_exact(1).is_err() {
        return Err(os.no_memory());
    }
    buttons.push(label);
    let shown = ErrorBox {
        category: Category::Error,
        bare_title: false,
        task,
        message,
        buttons,
        default: Some(0),
        cancel: None,
    };
    let mut request = Vec::new();
    if !shown.encode(&mut request) {
        return Err(os.no_memory());
    }
    os.desktop_relay(&request, &mut Vec::new())?;
    Ok(())
}

/// The most bytes of a canonical name the Filer reads: a path within
/// [`NAME_MOST`] and the filing system, special field and disc that name it.
const CANONICAL_MOST: usize = 2 * NAME_MOST;

/// `name` made canonical, as `OS_FSControl` 37 makes it: its length asked
/// first and that much room given, a name that then does not fit refused as
/// one too long.
pub(crate) fn canonical(os: &mut Os<'_>, name: &[u8]) -> Result<Vec<u8>, Fail> {
    os.with_text(name, 0, |os, at| {
        let mut sized = Regs::default();
        sized.r[..6].copy_from_slice(&[CANONICALISE, at, 0, 0, 0, 0]);
        os.perform(X | FS_CONTROL, &mut sized)?;
        // What is spare counts the terminator's byte: in no room, below zero
        // by the name's length.
        let room = 1u32.wrapping_sub(sized.r[5]);
        if !(1..=len32(CANONICAL_MOST)).contains(&room) {
            return Err(os.buffer_overflow());
        }
        os.with_rma_block(room, |os, buffer| {
            let mut regs = Regs::default();
            regs.r[..6].copy_from_slice(&[CANONICALISE, at, buffer, 0, 0, room]);
            os.perform(X | FS_CONTROL, &mut regs)?;
            let (text, ended) = os.read_until(buffer, room as usize, |b| b == 0)?;
            if regs.r[5].cast_signed() <= 0 || !ended {
                return Err(os.buffer_overflow());
            }
            Ok(text)
        })
    })
}

/// FileSwitch's error for `name` being of `kind`, as `OS_File` 19 gives it.
pub(crate) fn object_error(os: &mut Os<'_>, name: &[u8], kind: u32) -> Fail {
    let made = os.with_text(name, 0, |os, at| {
        let mut regs = Regs::default();
        regs.r[..3].copy_from_slice(&[MAKE_ERROR, at, kind]);
        os.perform(X | OS_FILE, &mut regs)
    });
    match made {
        Err(fail) => fail,
        Ok(()) => os.no_memory(),
    }
}

/// `*Filer_CloseDir`: nothing, the file manager's windows being the user's.
#[expect(clippy::unnecessary_wraps, reason = "a command's signature")]
fn close_dir(_os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Ok(())
}

/// The one name a command's tail gives.
fn named(os: &mut Os<'_>, tail: u32) -> Result<Vec<u8>, Fail> {
    Ok(os
        .command_parameters(tail)?
        .into_iter()
        .next()
        .unwrap_or_default())
}

/// `*Filer_Boot`: the application R0's tail names booted.
fn boot(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let application = named(os, regs.r[0])?;
    for (leaf, command) in [(&b".!Boot"[..], RUN), (b".!Sprites", ICON_SPRITES)] {
        let object =
            tairix_util::fallible::joined(&[&application, leaf]).ok_or_else(|| os.no_memory())?;
        if os.object_kind(&object)? == FILE {
            let line =
                tairix_util::fallible::joined(&[command, &object]).ok_or_else(|| os.no_memory())?;
            return os.perform_line(&line);
        }
    }
    Ok(())
}

/// `*Filer_Run`: what R0's tail names started, in a context of its own, the
/// Wimp's next slot its program's; one missing refused as FileSwitch refuses
/// it. A Shift-run of an application runs it, as RISC OS 5.30's does.
fn run(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let object = read(os, RUN_KEYS, regs.r[0], RUN_SYNTAX, |os, block| {
        Ok(given(os, block, RUN_OBJECT_AT)?.unwrap_or_default())
    })?;
    let kind = os.object_kind(&object)?;
    if kind == NOT_FOUND {
        return Err(object_error(os, &object, kind));
    }
    let line = tairix_util::fallible::joined(&[RUN, &object]).ok_or_else(|| os.no_memory())?;
    let mut slot = Regs::default();
    slot.r[..2].copy_from_slice(&[u32::MAX, u32::MAX]);
    os.perform(X | wimp::SLOT_SIZE, &mut slot)?;
    os.ask_start(&line, slot.r[1], false)?;
    Ok(())
}

/// A preference command's parameters at R0's tail validated against `keys`.
fn validated(os: &mut Os<'_>, regs: &Regs, keys: &[u8], syntax: &str) -> Result<(), Fail> {
    read(os, keys, regs.r[0], syntax, |_, _| Ok(()))
}

fn truncation(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    validated(os, regs, TRUNCATION_KEYS, TRUNCATION_SYNTAX)
}

fn options(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    validated(os, regs, OPTIONS_KEYS, OPTIONS_SYNTAX)
}

fn layout(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    validated(os, regs, LAYOUT_KEYS, LAYOUT_SYNTAX)
}

fn dclick_hold(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    validated(os, regs, DCLICK_KEYS, DCLICK_SYNTAX)
}

fn visibility(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    validated(os, regs, VISIBILITY_KEYS, VISIBILITY_SYNTAX)
}

/// The refusal of a module's task started other than by `*Desktop`.
fn desktop_starts(os: &mut Os<'_>, title: &str) -> Fail {
    os.own_error(own, DESKTOP_STARTS, &[title.as_bytes()])
}

fn desktop_filer(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Err(desktop_starts(os, FILER.title))
}

fn desktop_ramfs_filer(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Err(desktop_starts(os, RAMFS_FILER.title))
}

fn desktop_resource_filer(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Err(desktop_starts(os, RESOURCE_FILER.title))
}
