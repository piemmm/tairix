//! The texts a program's routines are found in beside its own: the libraries
//! `LIBRARY` and `INSTALL` chain, and the files `OVERLAY` gives one room to
//! in turn. A routine's entry keeps which of those files it is in, and a call
//! of it gives that file the room again where another has it.

use tairix_openbasic::program::HEADER;

use super::lvalue::Element;
use super::next::{Next, Payload};
use super::routines::Routine;
use super::vars::{in_name, Name, Type};
use super::{len32, Machine, Step, Trap, MARGIN};
use crate::messages::Error;
use crate::token::{self, command};
use crate::value::{Text, Value};
use crate::workspace as ws;

/// A library's bytes before its lines: where the next one is.
pub(super) const LINK: u32 = 4;

/// The most libraries a list holds before the walk stops: a list the
/// program overwrote cannot hold it.
const LIBRARIES_MOST: u32 = 4096;

/// What `OVERLAY` allocates, as recorded, by its offsets.
mod overlay {
    /// The files' names: an array's elements, their number the word before
    /// them.
    pub(super) const NAMES: u32 = 0;
    /// The file that has the room.
    pub(super) const PRESENT: u32 = 4;
    /// The room's bytes.
    pub(super) const BYTES: u32 = 8;
    /// The room.
    pub(super) const ROOM: u32 = 12;
}

/// No overlay: what has the room before any file does, and where a routine of
/// the program or a library is.
pub(super) const NO_OVERLAY: u32 = u32::MAX;

/// A `DEF` found: its line, where its name ends, and the overlay it is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Def {
    pub(super) line: u32,
    pub(super) after_name: u32,
    pub(super) overlay: u32,
}

/// What the first line of a library names it: what follows its `REM`, or that
/// and a `>`.
fn named_by(line: &[u8]) -> Option<&[u8]> {
    let said = line
        .trim_ascii_start()
        .strip_prefix(&[token::REM])?
        .trim_ascii_start();
    let name = said.strip_prefix(b">").unwrap_or(said).trim_ascii_start();
    (!name.is_empty()).then_some(name)
}

impl Machine<'_, '_> {
    // Loading.

    /// A file a command or statement names: `LOAD`, `SAVE`, `TEXTLOAD`,
    /// `TEXTSAVE`, `APPEND` and `INSTALL` as commands, `LIBRARY` and
    /// `INSTALL` as statements.
    pub(crate) fn library(&mut self, payload: Payload, value: &Value) -> Step<Next> {
        let name = super::functions::string_of(value)?;
        let word = payload.word(0);
        let [which, ..] = word.to_le_bytes();
        if word & super::program::FILE_COMMAND != 0 {
            return self.file_command(which, name);
        }
        if word != 0 {
            self.install(name)?;
        } else {
            self.load_library(name)?;
        }
        Ok(Next::Done)
    }

    /// `APPEND`, and `INSTALL` as a command.
    pub(crate) fn library_file(&mut self, which: u8, name: &Text) -> Step<Next> {
        match which {
            command::APPEND => self.append(name)?,
            command::INSTALL => self.install(name)?,
            _ => return Err(Error::Mistake.into()),
        }
        Ok(Next::Done)
    }

    /// The bytes of the library file `name`, refused where they are more than
    /// `room`.
    fn library_length(&mut self, name: &Text, room: u32) -> Step<u32> {
        let (length, _) = self.file_length(name)?;
        if length > room {
            return Err(Error::NoLibraryRoom.into());
        }
        Ok(length)
    }

    /// The library file `name`, of `length` bytes, loaded at `at`: where its
    /// lines end, refused where it is not a tokenised program.
    fn library_lines(&mut self, name: &Text, at: u32, length: u32) -> Step<u32> {
        self.load_file_at(name, at)?;
        let end = self.program_extent(at).map_err(|_| Error::BadLibrary)?;
        if end - at > length {
            return Err(Error::BadLibrary.into());
        }
        Ok(end)
    }

    /// `LIBRARY`: a library loaded into the heap and linked first among
    /// the transient ones.
    fn load_library(&mut self, name: &Text) -> Step {
        let room = self.sp.saturating_sub(self.fsa);
        let length = self.library_length(name, room.saturating_sub(MARGIN + LINK))?;
        let end = self.library_lines(name, self.fsa + LINK, length)?;
        let size = (end - self.fsa).next_multiple_of(4);
        let at = self.allocate(size, Error::NoLibraryRoom)?;
        self.link_library(at, ws::LIBRARYLIST.at())
    }

    /// `INSTALL`: a library loaded below `HIMEM`, which it lowers, and
    /// linked first among the installed ones; only with nothing on the
    /// stack.
    fn install(&mut self, name: &Text) -> Step {
        if self.sp != self.himem
            && self
                .top_header()?
                .is_some_and(|h| h.kind != crate::stack::Kind::Guest)
        {
            return Err(Error::CannotInstall.into());
        }
        let (length, _) = self.file_length(name)?;
        let size = length
            .checked_add(LINK)
            .and_then(|bytes| bytes.checked_next_multiple_of(4))
            .ok_or(Error::NoLibraryRoom)?;
        let held = self.sp;
        let sp = held
            .checked_sub(size)
            .filter(|&sp| sp >= self.fsa.saturating_add(MARGIN))
            .ok_or(Error::NoLibraryRoom)?;
        let at = self.himem - size;
        // The stack moves below the library first, as the library's room is
        // the top of the stack's.
        let in_use = self.himem - held;
        self.os.as_caller().copy_bytes(held, sp, in_use)?;
        self.sp = sp;
        if let Err(failed) = self.library_lines(name, at + LINK, length) {
            self.os.as_caller().copy_bytes(sp, held, in_use)?;
            self.sp = held;
            return Err(failed);
        }
        self.link_library(at, ws::INSTALLLIST.at())?;
        self.himem = at;
        self.os.as_caller().write_word(ws::HIMEM.at(), at)?;
        Ok(())
    }

    /// The library at `at` made the first of those `list` heads.
    fn link_library(&mut self, at: u32, list: u32) -> Step {
        let next = self.os.as_caller().read_word(list)?;
        self.os.as_caller().write_word(at, next)?;
        Ok(self.os.as_caller().write_word(list, at)?)
    }

    // Overlays.

    /// `OVERLAY a$()`: room made for the longest of the files the array
    /// names, one the array names nothing in or no file answers to passed
    /// over.
    pub(crate) fn overlay_statement(&mut self) -> Step<Next> {
        self.skip_spaces()?;
        let name = self
            .read_name()?
            .filter(Name::is_array)
            .ok_or(Error::UnknownArray)?;
        let array = self.variable(&name, false)?.ok_or(Error::UnknownArray)?;
        if name.kind() != Type::Str || !self.take(b')')? {
            return Err(Error::NeedStringArray.into());
        }
        let shape = self.shape(array.address, Element::Str)?;
        let names = self.element_at(&shape, 0).address;
        let mut longest = 0;
        for n in 0..shape.total() {
            if let Some(file) = self.overlay_name(names, n)? {
                longest = longest.max(self.file_found(&file)?.unwrap_or(0));
            }
            self.os.yield_point()?;
        }
        let room = longest
            .checked_next_multiple_of(4)
            .ok_or(Error::NoLibraryRoom)?;
        let size = room
            .checked_add(overlay::ROOM)
            .ok_or(Error::NoLibraryRoom)?;
        let overlays = self.allocate(size, Error::NoLibraryRoom)?;
        self.set_overlay_word(overlays, overlay::NAMES, names)?;
        self.set_overlay_word(overlays, overlay::PRESENT, NO_OVERLAY)?;
        self.set_overlay_word(overlays, overlay::BYTES, room)?;
        self.os.as_caller().write_word(ws::OVERPTR.at(), overlays)?;
        Ok(Next::Done)
    }

    /// What `OVERLAY` last allocated, where anything is.
    fn overlays(&mut self) -> Step<Option<u32>> {
        let at = self.os.as_caller().read_word(ws::OVERPTR.at())?;
        Ok((at != 0).then_some(at))
    }

    fn overlay_word(&mut self, overlays: u32, offset: u32) -> Step<u32> {
        let at = overlays.wrapping_add(offset);
        Ok(self.os.as_caller().read_word(at)?)
    }

    fn set_overlay_word(&mut self, overlays: u32, offset: u32, word: u32) -> Step {
        let at = overlays.wrapping_add(offset);
        Ok(self.os.as_caller().write_word(at, word)?)
    }

    /// The name of file `n` of those at `names`, where it is not empty.
    fn overlay_name(&mut self, names: u32, n: u32) -> Step<Option<Text>> {
        let size = Element::Str.place().bytes(self.dialect());
        let name = self.read_sib(names.wrapping_add(size.wrapping_mul(n)))?;
        Ok((name.len() > 0).then_some(name))
    }

    /// The overlay that has the room, and where its lines start.
    fn overlay_present(&mut self) -> Step<Option<(u32, u32)>> {
        let Some(overlays) = self.overlays()? else {
            return Ok(None);
        };
        let n = self.overlay_word(overlays, overlay::PRESENT)?;
        Ok((n != NO_OVERLAY).then(|| (n, overlays.wrapping_add(overlay::ROOM))))
    }

    /// File `n` given the room of `overlays`: false, whatever has the room
    /// left in it, where the array has no name for it.
    fn give_room(&mut self, overlays: u32, n: u32) -> Step<bool> {
        let names = self.overlay_word(overlays, overlay::NAMES)?;
        let count = self.os.as_caller().read_word(names.wrapping_sub(4))?;
        let name = if n < count {
            self.overlay_name(names, n)?
        } else {
            None
        };
        let Some(name) = name else {
            return Ok(false);
        };
        let room = self.overlay_word(overlays, overlay::BYTES)?;
        let length = self.library_length(&name, room)?;
        self.set_overlay_word(overlays, overlay::PRESENT, NO_OVERLAY)?;
        self.library_lines(&name, overlays.wrapping_add(overlay::ROOM), length)?;
        self.set_overlay_word(overlays, overlay::PRESENT, n)?;
        Ok(true)
    }

    /// Overlay `n`, which a routine about to run is in, given the room unless
    /// it has it.
    pub(super) fn bring_in(&mut self, n: u32) -> Step {
        let overlays = self.overlays()?.ok_or(Error::NoSuchRoutine)?;
        if self.overlay_word(overlays, overlay::PRESENT)? != n && !self.give_room(overlays, n)? {
            return Err(Error::NoSuchRoutine.into());
        }
        Ok(())
    }

    /// The current overlay's section of `LVAR`: its file's name and its first
    /// line.
    pub(super) fn lvar_overlay(&mut self) -> Step {
        let (Some(overlays), Some((n, text))) = (self.overlays()?, self.overlay_present()?) else {
            return Ok(());
        };
        let names = self.overlay_word(overlays, overlay::NAMES)?;
        let name = self.overlay_name(names, n)?.unwrap_or(Text::EMPTY);
        self.output(b"Current Overlay (from \"")?;
        self.output(name.as_bytes())?;
        self.output(b"\"):")?;
        self.newline()?;
        self.lvar_first_line(text)
    }

    // Finding.

    /// What `look` finds in the first of the program, its libraries and the
    /// installed ones it finds anything in, each given by where its lines
    /// start.
    fn in_texts<T>(
        &mut self,
        mut look: impl FnMut(&mut Self, u32) -> Step<Option<T>>,
    ) -> Step<Option<T>> {
        if let Some(found) = look(self, self.page)? {
            return Ok(Some(found));
        }
        for list in [ws::LIBRARYLIST.at(), ws::INSTALLLIST.at()] {
            let mut library = self.os.as_caller().read_word(list)?;
            for _ in 0..LIBRARIES_MOST {
                if library == 0 {
                    break;
                }
                if let Some(found) = look(self, library.wrapping_add(LINK))? {
                    return Ok(Some(found));
                }
                library = self.os.as_caller().read_word(library)?;
            }
        }
        Ok(None)
    }

    /// The `DEF` of `routine` `name`: in the program, a library or, last, an
    /// overlay. The one that has the room is looked through first, then each
    /// from the first on as it is given it.
    pub(super) fn find_def(&mut self, routine: Routine, name: &[u8]) -> Step<Option<Def>> {
        let found = self.in_texts(|m, text| m.def_in(text, NO_OVERLAY, routine, name))?;
        if found.is_some() {
            return Ok(found);
        }
        let Some(overlays) = self.overlays()? else {
            return Ok(None);
        };
        if let Some((n, text)) = self.overlay_present()? {
            if let Some(def) = self.def_in(text, n, routine, name)? {
                return Ok(Some(def));
            }
        }
        let names = self.overlay_word(overlays, overlay::NAMES)?;
        let count = self.os.as_caller().read_word(names.wrapping_sub(4))?;
        for n in 0..count {
            if self.give_room(overlays, n)? {
                let text = overlays.wrapping_add(overlay::ROOM);
                if let Some(def) = self.def_in(text, n, routine, name)? {
                    return Ok(Some(def));
                }
            }
            self.os.yield_point()?;
        }
        Ok(None)
    }

    /// The `DEF` of `routine` `name` among the lines from `text`, those of
    /// `overlay`.
    fn def_in(
        &mut self,
        text: u32,
        overlay: u32,
        routine: Routine,
        name: &[u8],
    ) -> Step<Option<Def>> {
        let mut line = text;
        while let Some(length) = self.line_length(line)? {
            let mut at = self.past_spaces(line.wrapping_add(len32(HEADER)))?;
            if self.byte_at(at)? == token::DEF {
                at = self.past_spaces(at.wrapping_add(1))?;
                if self.byte_at(at)? == routine.token() {
                    at = at.wrapping_add(1);
                    let mut matched = true;
                    for &b in name {
                        if self.byte_at(at)? != b {
                            matched = false;
                            break;
                        }
                        at = at.wrapping_add(1);
                    }
                    if matched && !in_name(self.byte_at(at)?) {
                        return Ok(Some(Def {
                            line,
                            after_name: at,
                            overlay,
                        }));
                    }
                }
            }
            line = line.wrapping_add(length);
            self.os.yield_point()?;
        }
        Ok(None)
    }

    /// The first byte from `at` on that is no space.
    fn past_spaces(&mut self, mut at: u32) -> Step<u32> {
        while self.byte_at(at)? == b' ' {
            at = at.wrapping_add(1);
        }
        Ok(at)
    }

    /// Where the lines of the text holding `at` start, and which of them it
    /// is in, by its CR's address: none outside the program, its libraries and
    /// the overlay that has the room.
    pub(super) fn text_holding(&mut self, at: u32) -> Step<Option<(u32, u32)>> {
        let found = self.in_texts(|m, text| m.line_in(text, at))?;
        if found.is_some() {
            return Ok(found);
        }
        match self.overlay_present()? {
            Some((_, text)) => self.line_in(text, at),
            None => Ok(None),
        }
    }

    /// `text` and the line among those from it that `at` is in. Lines past
    /// one the program broke hold nothing: what asks may be reporting an
    /// error, and that would be another.
    fn line_in(&mut self, text: u32, at: u32) -> Step<Option<(u32, u32)>> {
        let mut line = text;
        while line <= at {
            let length = match self.line_length(line) {
                Ok(Some(length)) => length,
                Ok(None) | Err(Trap::Basic(_)) => break,
                Err(trap) => return Err(trap),
            };
            if at - line < length {
                return Ok(Some((text, line)));
            }
            line = line.saturating_add(length);
            self.os.yield_point()?;
        }
        Ok(None)
    }

    /// Whether `at` is in the overlays' room, where the lines of one file
    /// give way to another's: in none where what `OVERLAY` allocated can no
    /// longer be read, as an error is told by its line too.
    pub(super) fn in_overlay_room(&mut self, at: u32) -> Step<bool> {
        let Some(overlays) = self.overlays()? else {
            return Ok(false);
        };
        let bytes = overlays.wrapping_add(overlay::BYTES);
        let room = self.os.as_caller().peek_word(bytes).unwrap_or(0);
        Ok(at.wrapping_sub(overlays.wrapping_add(overlay::ROOM)) < room)
    }

    /// The library or overlay `line` is in named after the error text
    /// `text`, as far as it fits: a program's own line is in none, and one
    /// whose first line is no `REM` has no name.
    pub(super) fn tell_library(&mut self, text: &mut Text, line: u32) -> Step {
        let library = self.text_holding(line)?.map(|(library, _)| library);
        let Some(library) = library.filter(|&library| library != self.page) else {
            return Ok(());
        };
        let Some(length) = self.line_length(library)? else {
            return Ok(());
        };
        let first = library.wrapping_add(len32(HEADER));
        let first = self.copied(first, length as usize - HEADER)?;
        if let Some(name) = named_by(&first) {
            for part in [b" in \"".as_slice(), name, b"\""] {
                text.push_fitting(part);
            }
        }
        Ok(())
    }
}
