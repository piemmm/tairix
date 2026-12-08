//! The Pinboard (`plans/RISCOS-EMULATOR.md` §9.2), bridged: the desktop's
//! pinboard and backdrop are TAIRiX's and the user's own, so each command is
//! validated as RISC OS 5.30's Pinboard validates it — a missing object, a
//! bad switch and an expression that will not evaluate refused alike — and
//! nothing a session pins or sets reaches them.

use tairix_riscos_kernel::error::{Error, BAD_PARAMETERS};
use tairix_riscos_kernel::filing::filetype::TEXT;
use tairix_riscos_kernel::filing::fs::kind::NOT_FOUND;
use tairix_riscos_kernel::module::{Builtin, Command, Resource};
use tairix_riscos_kernel::msgtrans::{Own, OwnFile};
use tairix_riscos_kernel::os::{Fail, Os, Regs, World};
use tairix_riscos_kernel::swi::os::file::READ_INFO;
use tairix_riscos_kernel::swi::os::FILE;
use tairix_riscos_kernel::swi::X;

use crate::filer::{given, ARGS_ROOM, DESKTOP_STARTS};

/// The Pinboard's messages, in TAIRiX Bridge's own words.
const MESSAGES: &[u8] = include_bytes!("../resources/Pinboard/Messages");
const MESSAGES_FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.Pinboard.Messages\0");

/// A backdrop asked to be both centred and tiled, or scaled: numbered as
/// RISC OS 5.30's Pinboard numbers it.
const ONE_PLACING: Error = Error {
    number: 0xB00,
    token: "OnePlacing",
};

const PIN_KEYS: &[u8] = b"path/A,x/A/E,y/A/E\0";
const BACKDROP_KEYS: &[u8] = b"Colour/K/E,TextColour/K/E,Centre/S,Tile/S,Scale/S,Remove/S,path\0";
/// Its options; a word after them is taken and left, as RISC OS 5.30 takes
/// one.
const OPTIONS_KEYS: &[u8] =
    b"Grid/S,IconiseTo/K,IconiseStackVertical/S,TidyTo/K,TidyStackVertical/S,rest\0";
/// Where `PIN_KEYS` puts its path, `BACKDROP_KEYS` its placings and path,
/// and `OPTIONS_KEYS` its corners.
const PIN_PATH_AT: u32 = 0;
const PLACINGS_AT: [u32; 3] = [8, 12, 16];
const BACKDROP_PATH_AT: u32 = 24;
const CORNERS_AT: [u32; 2] = [4, 12];
/// The corners icons gather in, as `-IconiseTo` and `-TidyTo` name them.
const CORNERS: [&[u8]; 4] = [b"TopLeft", b"TopRight", b"BottomLeft", b"BottomRight"];

/// The Pinboard.
pub static PINBOARD: Builtin = Builtin {
    title: "Pinboard",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[
        Command::new(
            "Desktop_Pinboard",
            (0, 0),
            "*Desktop_Pinboard is how *Desktop starts the Pinboard's task: the desktop's pinboard is TAIRiX's, so it is refused.",
            Some("Syntax: *Desktop_Pinboard"),
            desktop_pinboard,
        ),
        Command::new(
            "AddTinyDir",
            (0, 1),
            "*AddTinyDir takes an object for RISC OS's icon bar directory; the desktop's icon bar is TAIRiX's.",
            Some("Syntax: *AddTinyDir [<object>]"),
            taken,
        ),
        Command::new(
            "RemoveTinyDir",
            (0, 1),
            "*RemoveTinyDir takes an object off RISC OS's icon bar directory; the desktop's icon bar is TAIRiX's.",
            Some("Syntax: *RemoveTinyDir [<object>]"),
            taken,
        ),
        Command::new(
            "Pinboard",
            (0, 0),
            "*Pinboard clears RISC OS's pinboard; the desktop's pinboard is the user's own.",
            Some("Syntax: *Pinboard"),
            taken,
        ),
        Command::new(
            "Pin",
            (3, 3),
            "*Pin takes an object to pin on RISC OS's pinboard at a place; the desktop's pinboard is the user's own, so nothing is pinned there.",
            Some("Syntax: *Pin <object> <x> <y>"),
            pin,
        ),
        Command::new(
            "BackDrop",
            (0, 8),
            "*BackDrop takes a backdrop for RISC OS's pinboard; the desktop's backdrop is the user's own, so it is left as it is.",
            Some("Syntax: *BackDrop [-Colour <&BBGGRR00>] [-TextColour <&BBGGRR00>] [-Centre|-Tile|-Scale|-Remove] [<sprite file>]"),
            backdrop,
        ),
        Command::new(
            "PinboardOptions",
            (0, 8),
            "*PinboardOptions takes how RISC OS's pinboard places its icons; the desktop's pinboard keeps its own.",
            Some("Syntax: *PinboardOptions [-Grid] [-IconiseTo <corner>] [-IconiseStackVertical] [-TidyTo <corner>] [-TidyStackVertical]"),
            options,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[Resource {
        name: "Resources.Pinboard.Messages",
        file_type: TEXT,
        data: MESSAGES,
    }],
    code: None,
};

/// What the Pinboard holds while it is active: its messages, opened.
struct Pinboard {
    own: Own,
    workspace: u32,
}

fn own(world: &mut World) -> Option<&mut Own> {
    world
        .extension::<Pinboard>()
        .map(|pinboard| &mut pinboard.own)
}

fn init(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let workspace = os.rma_claim(MESSAGES_FILE.room())?;
    let held = MESSAGES_FILE
        .place(os, workspace)
        .and_then(|own| os.hold_extension(Pinboard { own, workspace }));
    if let Err(failure) = held {
        os.rma_free(workspace)?;
        return Err(failure);
    }
    Ok(())
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.close_own(own)?;
    let workspace = os
        .extension::<Pinboard>()
        .map(|pinboard| pinboard.workspace);
    os.release_extension::<Pinboard>();
    match workspace {
        Some(workspace) => os.rma_free(workspace),
        None => Ok(()),
    }
}

#[expect(clippy::unnecessary_wraps, reason = "a command's signature")]
fn taken(_os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Ok(())
}

fn desktop_pinboard(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    Err(os.own_error(own, DESKTOP_STARTS, &[PINBOARD.title.as_bytes()]))
}

/// FileSwitch's refusal of `name` where it names nothing, as `OS_File` 5
/// reads it, the error any other read gives its own.
fn exists(os: &mut Os<'_>, name: &[u8]) -> Result<(), Fail> {
    os.with_text(name, 0, |os, at| {
        let mut read = Regs::default();
        read.r[..2].copy_from_slice(&[READ_INFO, at]);
        os.perform(X | FILE, &mut read)?;
        if read.r[0] == NOT_FOUND {
            let mut made = Regs::default();
            made.r[..3].copy_from_slice(&[
                tairix_riscos_kernel::swi::os::file::MAKE_ERROR,
                at,
                NOT_FOUND,
            ]);
            os.perform(X | FILE, &mut made)?;
        }
        Ok(())
    })
}

/// `*Pin`: its place evaluated and its object found, as RISC OS 5.30's
/// Pinboard does before it pins one.
fn pin(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let path = os.with_read_args(PIN_KEYS, regs.r[0], ARGS_ROOM, |os, block, _| {
        given(os, block, PIN_PATH_AT)
    })?;
    match path {
        Some(path) => exists(os, &path),
        None => Err(os.error(BAD_PARAMETERS)),
    }
}

/// `*BackDrop`: one placing at most, its colours evaluated, and the sprite
/// file it names found.
fn backdrop(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (placings, path) =
        os.with_read_args(BACKDROP_KEYS, regs.r[0], ARGS_ROOM, |os, block, _| {
            let mut placings = 0;
            for at in PLACINGS_AT {
                placings += usize::from(os.read_word(block + at)? != 0);
            }
            Ok((placings, given(os, block, BACKDROP_PATH_AT)?))
        })?;
    if placings > 1 {
        return Err(os.own_error(own, ONE_PLACING, &[]));
    }
    match path {
        Some(path) => exists(os, &path),
        None => Ok(()),
    }
}

/// `*PinboardOptions`: each corner one of the four, and no line begun by an
/// unknown switch, which `OS_ReadArgs` stops at without an error.
fn options(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = regs.r[0];
    let cornered = os.with_read_args(OPTIONS_KEYS, tail, ARGS_ROOM, |os, block, end| {
        if end < tail {
            return Ok(false);
        }
        for at in CORNERS_AT {
            if let Some(corner) = given(os, block, at)? {
                if !CORNERS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(&corner))
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })?;
    if cornered {
        Ok(())
    } else {
        Err(os.error(BAD_PARAMETERS))
    }
}
