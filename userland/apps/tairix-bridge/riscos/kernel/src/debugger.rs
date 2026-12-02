//! Debugger 2.08 (`plans/RISCOS-EMULATOR.md` §15.4): its disassembly SWIs,
//! its commands and breakpoints, and the corpus that holds its disassembly
//! to RISC OS 5.30's.

mod commands;
pub mod corpus;
pub mod show;

pub(crate) use commands::reached;

use alloc::vec::Vec;
use core::fmt::{self, Write};

use tairix_riscos_arm::instruction::listing::{
    Kind, Listing, Need, Phrase, Register, Sink, SwiNames, Warning, LISTED, MOST_REMARKS,
};

use crate::module::{Builtin, Resource, Swis, SWI_OUT_OF_RANGE};
use crate::msgtrans::{Own, OwnFile};
use crate::os::{len32, Fail, Os, Regs, Unwind, World};
use crate::swi::chunk::DEBUGGER as CHUNK;
use crate::swi::{os as os_swi, X};

/// Its messages.
const MESSAGES: &[u8] = include_bytes!("../resources/Debugger/Messages");
const MESSAGES_FILE: OwnFile = OwnFile::named(b"Resources:$.Resources.Debugger.Messages\0");

/// The longest line it writes: an instruction's text and its remarks, each
/// in the longest words a territory is expected to give them.
const LINE_ROOM: u32 = 256;
/// The room a SWI's name is asked for in.
const NAME_ROOM: u32 = 64;

/// Its workspace: its messages' file, the line a disassembly SWI answers,
/// and the room a SWI's name is asked for in.
const LINE_AT: u32 = MESSAGES_FILE.room();
const NAME_AT: u32 = LINE_AT + LINE_ROOM;
const WORKSPACE: u32 = NAME_AT + NAME_ROOM;

/// The module's state.
struct Debugger {
    own: Own,
    workspace: u32,
    /// The breakpoint the program is stopped at, at the innermost stop.
    stopped: Option<u32>,
    /// `*Continue` was typed at that stop's prompt.
    continuing: bool,
}

/// `Debugger`.
pub(crate) static DEBUGGER: Builtin = Builtin {
    title: "Debugger",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: CHUNK,
        prefix: "Debugger",
        names: &["Disassemble", "DisassembleThumb"],
        handler: swi,
    }),
    services: None,
    commands: &commands::COMMANDS,
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    vectors: &[],
    resources: &[Resource {
        name: "Resources.Debugger.Messages",
        file_type: crate::filing::filetype::TEXT,
        data: MESSAGES,
    }],
    code: None,
};

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Debugger>().map(|state| &mut state.own)
}

/// The module's state, while it is initialised.
fn state<'a>(os: &'a mut Os<'_>) -> Result<&'a mut Debugger, Fail> {
    if os.extension::<Debugger>().is_none() {
        return Err(os.error_with(SWI_OUT_OF_RANGE, &[DEBUGGER.title.as_bytes()]));
    }
    os.extension::<Debugger>()
        .ok_or(Fail::Unwind(Unwind::Ended(crate::os::Ended::Fault)))
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let workspace = os.rma_claim(WORKSPACE)?;
    os.write_word(regs.r[12], workspace)?;
    let own = MESSAGES_FILE.place(os, workspace)?;
    os.hold_extension(Debugger {
        own,
        workspace,
        stopped: None,
        continuing: false,
    })?;
    Ok(())
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    os.clear_guest_breakpoints()?;
    os.close_own(own)?;
    os.release_extension::<Debugger>();
    Ok(())
}

fn swi(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    let workspace = state(os)?.workspace;
    let [word, address, ..] = regs.r;
    let mut names = Names::new(os, workspace);
    let listing = match offset {
        0 => tairix_riscos_arm::a32::listing(word, address, LISTED, &mut names),
        1 => tairix_riscos_arm::t32::thumb_listing((word & 0xFFFF) as u16, address, &mut names),
        _ => return Err(os.error_with(SWI_OUT_OF_RANGE, &[DEBUGGER.title.as_bytes()])),
    };
    if let Some(unwind) = names.unwound {
        return Err(Fail::Unwind(unwind));
    }
    let line = line(os, &listing)?;
    let at = workspace + LINE_AT;
    let length = line.len().min(LINE_ROOM as usize - 1);
    os.write_bytes(at, &line[..length])?;
    os.write_byte(at + len32(length), 0)?;
    regs.r[1] = at;
    regs.r[2] = len32(length);
    Ok(())
}

/// `listing` in the module's words.
pub(super) fn line(os: &mut Os<'_>, listing: &Listing) -> Result<Vec<u8>, Fail> {
    let kinds = kinds(listing);
    let mut words: Vec<(Kind, Vec<u8>)> = Vec::new();
    for kind in kinds.into_iter().flatten() {
        if words.iter().all(|(seen, _)| *seen != kind) {
            let text = os.own_text(own, token(kind), &[])?;
            words.try_reserve(1).map_err(|_| os.no_memory())?;
            words.push((kind, text));
        }
    }
    let mut line = Line(Vec::new());
    listing.write(&mut line, &|kind, out| {
        if let Some((_, text)) = words.iter().find(|(seen, _)| *seen == kind) {
            out.put(text);
        }
    });
    Ok(line.0)
}

/// The kinds a line names: its phrase, or each remark of a kind.
fn kinds(listing: &Listing) -> [Option<Kind>; MOST_REMARKS] {
    let mut kinds = [None; MOST_REMARKS];
    match listing {
        Listing::Phrase(phrase) => kinds[0] = Some(Kind::Phrase(*phrase)),
        Listing::Instruction { remarks, .. } => {
            for (slot, remark) in kinds.iter_mut().zip(remarks.iter().flatten()) {
                *slot = remark.kind();
            }
        }
    }
    kinds
}

/// A line's bytes, held whole: the host has room for one line at a time.
struct Line(Vec<u8>);

impl Sink for Line {
    fn put(&mut self, bytes: &[u8]) {
        if self.0.try_reserve(bytes.len()).is_ok() {
            self.0.extend_from_slice(bytes);
        }
    }
}

/// The token a kind's words are under in its messages.
const fn token(kind: Kind) -> &'static str {
    match kind {
        Kind::Phrase(Phrase::Undefined) => "Undefined",
        Kind::Phrase(Phrase::Unpredictable) => "Unpredictable",
        Kind::Needs(need) => match need {
            Need::V5 => "NeedsV5",
            Need::V5te => "NeedsV5TE",
            Need::V6 => "NeedsV6",
            Need::V6k => "NeedsV6K",
            Need::V6t2 => "NeedsV6T2",
            Need::V7 => "NeedsV7",
            Need::V7mp => "NeedsV7MP",
            Need::V7ve => "NeedsV7VE",
            Need::V8 => "NeedsV8",
            Need::V8_1 => "NeedsV81",
            Need::V8_4 => "NeedsV84",
            Need::Vfp => "NeedsVFP",
            Need::Vfp3 => "NeedsVFP3",
            Need::Vfp3Half => "NeedsVFP3Half",
            Need::Vfp4 => "NeedsVFP4",
            Need::Asimd => "NeedsSIMD",
            Need::AsimdFp => "NeedsSIMDFP",
            Need::Asimd2Fp => "NeedsSIMD2FP",
            Need::AsimdHalf => "NeedsSIMDHalf",
            Need::VfpOrAsimd => "NeedsEither",
            Need::Crypto => "NeedsCrypto",
        },
        Kind::Register(register) => match register {
            Register::Id => "CP15ID",
            Register::Control => "CP15Control",
            Register::TranslationTableBase => "CP15TTB",
            Register::DomainAccessControl => "CP15Domains",
            Register::FaultStatus => "CP15FaultStatus",
            Register::FaultAddress => "CP15FaultAddress",
            Register::CacheOperations => "CP15Cache",
            Register::TlbOperations => "CP15TLB",
        },
        Kind::Warning(warning) => match warning {
            Warning::Unpredictable => "Unpredictably",
            Warning::NotR15 => "NotR15",
            Warning::PcWriteback => "PCWriteback",
            Warning::RdIsRn => "RdIsRn",
            Warning::RdIsRm => "RdIsRm",
            Warning::RmIsRn => "RmIsRn",
            Warning::RdLoIsRdHi => "RdLoIsRdHi",
            Warning::RdLoIsRm => "RdLoIsRm",
            Warning::ShiftByR15 => "ShiftByR15",
            Warning::StoresPc => "StoresPC",
            Warning::OddPair => "OddPair",
            Warning::RnInList => "RnInList",
            Warning::BytePc => "BytePC",
            Warning::WritebackAndUser => "WritebackUser",
            Warning::BadSpecialRegister => "BadSpecial",
        },
    }
}

/// SWI names as `OS_SWINumberToString` gives them, asked into the module's
/// workspace; a SWI no module names, which it calls `User`, has none, and
/// nor has one whose name could not be asked for. Control leaving while a
/// name is asked for is kept, to leave the SWI too.
pub(super) struct Names<'a, 'b> {
    os: &'a mut Os<'b>,
    workspace: u32,
    pub(super) unwound: Option<Unwind>,
}

impl<'a, 'b> Names<'a, 'b> {
    pub(super) const fn new(os: &'a mut Os<'b>, workspace: u32) -> Self {
        Self {
            os,
            workspace,
            unwound: None,
        }
    }

    fn name(&mut self, number: u32) -> Result<Option<Vec<u8>>, Fail> {
        let at = self.workspace + NAME_AT;
        let mut regs = Regs::default();
        regs.r[..3].copy_from_slice(&[number, at, NAME_ROOM]);
        self.os
            .perform(X | os_swi::SWI_NUMBER_TO_STRING, &mut regs)?;
        let length = regs.r[2].saturating_sub(1).min(NAME_ROOM) as usize;
        let name = self.os.read_vec(at, length)?;
        Ok((!unnamed(&name) && name.is_ascii()).then_some(name))
    }
}

/// Whether `name` is what a SWI no module names is called, which a listing
/// gives as a number.
pub(crate) fn unnamed(name: &[u8]) -> bool {
    matches!(
        name,
        b"User" | b"XUser" | b"OS_Undefined" | b"XOS_Undefined"
    )
}

impl SwiNames for Names<'_, '_> {
    fn write_name(&mut self, number: u32, out: &mut dyn Write) -> Result<bool, fmt::Error> {
        match self.name(number) {
            Ok(Some(name)) => {
                out.write_str(core::str::from_utf8(&name).map_err(|_| fmt::Error)?)?;
                Ok(true)
            }
            Ok(None) | Err(Fail::Error(_)) => Ok(false),
            Err(Fail::Unwind(unwind)) => {
                self.unwound = Some(unwind);
                Ok(false)
            }
        }
    }
}
