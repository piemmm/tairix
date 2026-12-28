//! `OS_FSControl` 4, `*Run`'s call: the object a name finds through
//! `Run$Path` run as RISC OS 5 runs it — an application directory by its
//! `!Run`, an Absolute or untyped file as the application on the profile it
//! runs on, a Utility from the RMA, and any other through its type's
//! `@RunType` alias, handed the file's canonical name and the parameters
//! after it. The first file a context runs settles how many colours its
//! programs see the desktop in (`plans/RISCOS-EMULATOR.md` decision 13).

use alloc::vec::Vec;

use tairix_obey::command::MOST_LINE;
use tairix_riscos_kernel::aif;
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::error::Error;
use tairix_riscos_kernel::filing::filetype::{ABSOLUTE, UTILITY};
use tairix_riscos_kernel::filing::fs::stamp;
use tairix_riscos_kernel::filing::NOT_FOUND;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Entry, Fail, Os, Regs};
use tairix_riscos_kernel::release::DEEP_COLOUR;
use tairix_riscos_kernel::swi::os::{self as swi, fs_control as reason};
use tairix_riscos_kernel::swi::X;

use super::call::{Info, Need, DIRECTORY, FILE, IMAGE};
use super::name::{self, Search};
use super::{args, error};

/// The path a name to run is looked for along.
const RUN_PATH: &[u8] = b"Run$Path";
/// What an application directory is run by, and the program most run from it.
const RUN_FILE: &[u8] = b"!Run";
const RUN_IMAGE: &[u8] = b"!RunImage";
/// The workspace a Utility is given after its code, its stack's.
const UTILITY_WORKSPACE: u32 = 1024;

/// "No run action is set for files of type &%0".
const NO_RUN_TYPE: Error = Error {
    number: 0x409,
    token: "NoRunnerForType",
};
/// A file to run as the application that does not fit where it must be
/// loaded, a condition RISC OS 5 was never seen to report.
const NO_ROOM: Error = Error {
    number: 0x400,
    token: "NoRoomToRun",
};

/// `OS_FSControl` 4: the name at R1 run, the parameters after it its own.
pub(crate) fn run(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let name::Given {
        name: given,
        start,
        end,
    } = name::read_given(os, regs.r[1])?;
    let (_, tail) = os.skip_spaces(end)?;
    let (resolved, found) = name::find_named(os, &given, Search::Variable(RUN_PATH), Need::Length)?;
    let canonical = args::canonical(os, resolved.calls.number, resolved.whole())?;
    match found.kind {
        FILE | IMAGE => {
            settle_depth(os, &canonical, &found)?;
            run_file(os, &found, &canonical, start, tail)
        }
        DIRECTORY if name::leaf(&resolved.path).starts_with(b"!") => {
            let line = beneath(os, &canonical, RUN_FILE)?;
            run_line(os, Through::Run, &line, tail)
        }
        _ => Err(name::named_error(os, NOT_FOUND, &given)),
    }
}

/// The object `leaf` of the directory `canonical` names.
fn beneath(os: &mut Os<'_>, canonical: &[u8], leaf: &[u8]) -> Result<Vec<u8>, Fail> {
    let mut whole = Vec::new();
    if whole
        .try_reserve_exact(canonical.len() + 1 + leaf.len())
        .is_err()
    {
        return Err(os.no_memory());
    }
    whole.extend_from_slice(canonical);
    whole.push(b'.');
    whole.extend_from_slice(leaf);
    Ok(whole)
}

/// The depth the current context's programs see the desktop at settled by
/// `found`, named `canonical`, the first it runs: the Wimp's sixteen colours
/// for software from before RISC OS 3.5, which was made on a desktop of
/// those, and all there are for any other or one with no date. An application
/// is as new as its `!Run` or its `!RunImage`, whichever is the newer.
fn settle_depth(os: &mut Os<'_>, canonical: &[u8], found: &Info) -> Result<(), Fail> {
    if !os.desktop_depth_unsettled() {
        return Ok(());
    }
    let mut made = made(found);
    let leaf = name::leaf(canonical);
    if leaf.eq_ignore_ascii_case(RUN_FILE) {
        let directory = &canonical[..canonical.len().saturating_sub(leaf.len() + 1)];
        let image = beneath(os, directory, RUN_IMAGE)?;
        match name::find_named(os, &image, Search::Plain, Need::Length) {
            Ok((_, image)) => made = made.max(self::made(&image)),
            // One that cannot be looked at says nothing of its age.
            Err(Fail::Error(_)) => {}
            Err(unwind) => return Err(unwind),
        }
    }
    let depth = match made {
        Some(made) if made < DEEP_COLOUR => Depth::Bits4,
        _ => Depth::Bits32,
    };
    os.set_desktop_depth(depth)
}

/// When the file `found` was made, none for one with no date.
fn made(found: &Info) -> Option<u64> {
    let dated = matches!(found.kind, FILE | IMAGE) && stamp::type_of(found.load).is_some();
    dated
        .then(|| stamp::of(found.load, found.exec))
        .filter(|&made| made != 0)
}

/// The file `found`, named `canonical`, run by its type: the name as given at
/// `start`, its parameters at `tail`.
fn run_file(
    os: &mut Os<'_>,
    found: &Info,
    canonical: &[u8],
    start: u32,
    tail: u32,
) -> Result<(), Fail> {
    let Some(kind) = stamp::type_of(found.load) else {
        return application(
            os,
            (canonical, start, tail),
            (found.load, found.exec, found.length),
            false,
        );
    };
    match kind {
        ABSOLUTE => application(
            os,
            (canonical, start, tail),
            (APPLICATION, APPLICATION, found.length),
            found.length >= aif::HEADER_BYTES,
        ),
        UTILITY => utility(os, canonical, start, tail, found.length),
        kind => {
            let alias = alloc::format!("@RunType_{kind:03X}").into_bytes();
            let mut variable = b"Alias$".to_vec();
            variable.extend_from_slice(&alias);
            if os.variable_text(&variable)?.is_none() {
                return Err(error::fail(os, NO_RUN_TYPE, &[&alias[9..]]));
            }
            let mut line = alias;
            if line.try_reserve(1 + canonical.len()).is_err() {
                return Err(os.no_memory());
            }
            line.push(b' ');
            line.extend_from_slice(canonical);
            run_line(os, Through::Command, &line, tail)
        }
    }
}

/// What a line [`run_line`] builds is handed to.
#[derive(Clone, Copy)]
enum Through {
    /// `OS_FSControl` 4, as a name to run.
    Run,
    /// `OS_CLI`, as a command.
    Command,
}

/// `text`, the parameters at `tail` after it, handed on `through`.
fn run_line(os: &mut Os<'_>, through: Through, text: &[u8], tail: u32) -> Result<(), Fail> {
    let (parameters, _) = os.read_until(tail, MOST_LINE, |b| b < b' ')?;
    let mut line = Vec::new();
    if line.try_reserve(text.len() + 1 + parameters.len()).is_err() {
        return Err(os.no_memory());
    }
    line.extend_from_slice(text);
    if !parameters.is_empty() {
        line.push(b' ');
        line.extend_from_slice(&parameters);
    }
    match through {
        Through::Command => os.perform_line(&line),
        Through::Run => os.with_line(&line, b'\r', |os, at| {
            let mut call = Regs::default();
            call.r[..2].copy_from_slice(&[reason::RUN, at]);
            os.perform(X | swi::FS_CONTROL, &mut call)
        }),
    }
}

/// The file `canonical` loaded at `load` for `length` bytes as the
/// application, entered at `exec` on the profile it runs on, read from an AIF
/// header at its start where it `has_header`: the application space must
/// hold it, and its slot be one a program of that profile may have.
fn application(
    os: &mut Os<'_>,
    (canonical, start, tail): (&[u8], u32, u32),
    (load, exec, length): (u32, u32, u32),
    has_header: bool,
) -> Result<(), Fail> {
    let mut env = Regs::default();
    os.perform(X | swi::GET_ENV, &mut env)?;
    let limit = u64::from(env.r[1]);
    if load < APPLICATION || u64::from(load) + u64::from(length) > limit {
        return Err(error::fail(os, NO_ROOM, &[canonical]));
    }
    os.start_application(tail, load, start)?;
    load_at(os, canonical, load)?;
    let declared = if has_header {
        os.declared_bits(load)?
    } else {
        Bits::Bit26
    };
    let Ok(bits) = os.hold_program(Some(declared)) else {
        return Err(error::fail(os, NO_ROOM, &[canonical]));
    };
    Err(os.enter_application(bits, exec, |_| {}))
}

/// The Utility `canonical` loaded into the RMA and called in User mode, as
/// RISC OS 5 calls one: R0 the name as given at `start`, R1 the parameters at
/// `tail`, R3 its code, R12 the workspace after it and R13 that workspace's
/// end; its block let go once it returns, whatever it returns.
fn utility(
    os: &mut Os<'_>,
    canonical: &[u8],
    start: u32,
    tail: u32,
    length: u32,
) -> Result<(), Fail> {
    let Some(size) = length.checked_add(UTILITY_WORKSPACE) else {
        return Err(error::fail(os, NO_ROOM, &[canonical]));
    };
    let code = os.rma_claim(size)?;
    let called = load_at(os, canonical, code).and_then(|()| {
        let workspace = code.wrapping_add(length);
        let mut call = Regs::default();
        call.r[0] = start;
        call.r[1] = tail;
        call.r[3] = code;
        call.r[12] = workspace;
        let bits = os.caller_bits();
        os.call_routine(
            code,
            bits,
            Entry::User(workspace.wrapping_add(UTILITY_WORKSPACE)),
            &mut call,
        )
    });
    os.rma_free(code)?;
    called
}

/// The file `canonical` loaded at `address` by `OS_File` 255.
fn load_at(os: &mut Os<'_>, canonical: &[u8], address: u32) -> Result<(), Fail> {
    os.with_text(canonical, 0, |os, at| {
        let mut load = Regs::default();
        load.r[..4].copy_from_slice(&[swi::file::LOAD, at, address, 0]);
        os.perform(X | swi::FILE, &mut load)
    })
}
