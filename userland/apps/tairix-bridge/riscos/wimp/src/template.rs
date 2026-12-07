//! Templates (`plans/RISCOS-EMULATOR.md` §9.4), as genuine RISC OS 5.30
//! reads them: one template file open at a time, read through its handle as
//! each window is loaded. Its index — a 16-byte header, then 24-byte entries,
//! a zero word after the last — is searched from where the last search
//! stopped, a name matched by RISC OS's wildcards whatever its case. An
//! entry's data is read whole into the caller's buffer, and its indirected
//! data then copied item by item into the caller's workspace: the title's
//! first, then each icon's text, at its declared size, and validation
//! string, to its terminator, each pointer made to point at its copy; a text
//! of no size, or a validation pointer of nought or less, stays as it is.
//! Each font the title or an icon names by number is found once a load from
//! the file's font table, its handle counted in the caller's array.

use alloc::vec::Vec;

use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::font::FIND_FONT;
use tairix_riscos_kernel::swi::os::{FIND, GBPB};
use tairix_riscos_kernel::swi::X;

use crate::icon::{self, flag};
use crate::messages::{NO_TEMPLATE_ROOM, TEMPLATE_END, UNBOUND_FONT};
use crate::window::{self, DEFINITION, ICONS_MOST};

/// The file's header: where its font table lies, and three words kept.
const HEADER: u32 = 16;
/// An index entry: its data's place and size, its type and its name.
const ENTRY: u32 = 24;
/// The entries a search reads at once.
const ENTRIES_AT_ONCE: u32 = 16;
/// An entry's name: twelve bytes, a control character ending a shorter one.
const NAME: usize = 12;
/// A font table entry: its sizes across and down, in sixteenths of a point,
/// then its name.
const FONT: u32 = 48;
const FONT_NAME: u32 = 8;
/// `OS_Find`'s reason opening a file to read through `File$Path`, a missing
/// one or a directory refused.
pub(crate) const OPEN_TO_READ: u32 = 0x4C;
/// `OS_GBPB`'s reason reading from a given place.
const READ_AT: u32 = 3;
/// The handle a load reads with while no file is open, which FileSwitch
/// refuses as RISC OS refuses the one it closed.
const NO_FILE: u32 = 0;
/// Where a definition holds its title's flags and data, and its count of
/// icons.
const TITLE_FLAGS: u32 = window::at::TITLE_FLAGS;
const TITLE_DATA: u32 = window::at::TITLE;
const ICON_COUNT: u32 = window::at::ICON_COUNT;
/// The longest pattern a search takes, its terminator apart.
const PATTERN_MOST: usize = 255;
/// A pointer to no indirected item, and an array of no fonts.
const NONE: u32 = u32::MAX;

/// An index entry.
struct Entry {
    /// Its data's place in the file, and its size.
    at: u32,
    size: u32,
    /// Its name's twelve bytes, and how many are the name.
    name: [u8; NAME],
    length: usize,
}

impl Entry {
    fn of(bytes: &[u8]) -> Self {
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let mut name = [0; NAME];
        name.copy_from_slice(&bytes[12..12 + NAME]);
        Self {
            at: word(0),
            size: word(4),
            name,
            length: name.iter().position(|&b| b < b' ').unwrap_or(NAME),
        }
    }

    /// Its name.
    fn name(&self) -> &[u8] {
        &self.name[..self.length]
    }

    /// Its name as the caller is given it, with its terminator where it has
    /// one.
    fn given(&self) -> &[u8] {
        &self.name[..(self.length + 1).min(NAME)]
    }
}

/// Where an entry's data is read: the caller's buffer it was read into, or
/// the file at its place.
#[derive(Clone, Copy)]
enum Data {
    Buffer(u32),
    File { handle: u32, at: u32 },
}

impl Data {
    /// The word at `offset` into the data.
    fn word(self, os: &mut Os<'_>, offset: u32) -> Result<u32, Fail> {
        self.words(os, offset).map(|[word]| word)
    }

    /// The `N` words at `offset` into the data, at most four, read at once.
    fn words<const N: usize>(self, os: &mut Os<'_>, offset: u32) -> Result<[u32; N], Fail> {
        const { assert!(N <= 4) };
        let mut held = [0; 16];
        let bytes = &mut held[..4 * N];
        match self {
            Self::Buffer(at) => os.read_bytes(at.wrapping_add(offset), bytes)?,
            Self::File { handle, at } => {
                if read_file(os, handle, at.wrapping_add(offset), bytes)? < bytes.len() {
                    return Err(os.own_error(crate::own, TEMPLATE_END, &[]));
                }
            }
        }
        Ok(core::array::from_fn(|n| {
            u32::from_le_bytes([
                held[4 * n],
                held[4 * n + 1],
                held[4 * n + 2],
                held[4 * n + 3],
            ])
        }))
    }

    /// Where the string at `offset` stops, the data's `end` ending one with
    /// no terminator before it.
    fn stop(self, os: &mut Os<'_>, offset: u32, end: u32) -> Result<Stop, Fail> {
        let room = end.saturating_sub(offset);
        match self {
            Self::Buffer(at) => Ok(
                match os.position(at.wrapping_add(offset), room, |b| b < b' ')? {
                    Some(n) => Stop::Terminator(offset + n),
                    None => Stop::Ran(offset + room),
                },
            ),
            Self::File { handle, at } => {
                let mut chunk = [0; 64];
                let mut read = 0;
                while read < room {
                    let here = offset + read;
                    let want = (room - read).min(crate::len32(chunk.len())) as usize;
                    let got = read_file(os, handle, at.wrapping_add(here), &mut chunk[..want])?;
                    if let Some(n) = chunk[..got].iter().position(|&b| b < b' ') {
                        return Ok(Stop::Terminator(here + crate::len32(n)));
                    }
                    read += crate::len32(got);
                    if got < want {
                        break;
                    }
                    os.yield_point().map_err(Fail::Unwind)?;
                }
                Ok(Stop::Ran(offset + read))
            }
        }
    }
}

/// Where a string in an entry's data stops: at its terminator, or where the
/// data ran out first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Terminator(u32),
    Ran(u32),
}

impl Stop {
    /// Whether the string at `offset`, at or past the one this is the stop
    /// of, stops here too: no terminator lies between.
    const fn covers(self, offset: u32) -> bool {
        match self {
            Self::Terminator(at) => offset <= at,
            Self::Ran(_) => true,
        }
    }

    /// The bytes of the string at `offset`, to and with its terminator.
    const fn length_from(self, offset: u32) -> u32 {
        match self {
            Self::Terminator(at) => at - offset + 1,
            Self::Ran(at) => at.saturating_sub(offset),
        }
    }
}

/// The lengths of the strings the items at `strings` copy, each found by
/// `stop_of` from its place in the data: in order of place, so no part of
/// the data is read twice however many items share it.
fn measure(
    items: &mut [Item],
    strings: &mut [usize],
    mut stop_of: impl FnMut(u32) -> Result<Stop, Fail>,
) -> Result<(), Fail> {
    strings.sort_unstable_by_key(|&n| items[n].from);
    let mut last: Option<Stop> = None;
    for &n in &*strings {
        let from = items[n].from;
        let stop = match last {
            Some(stop) if stop.covers(from) => stop,
            _ => stop_of(from)?,
        };
        last = Some(stop);
        items[n].length = stop.length_from(from);
    }
    Ok(())
}

/// Up to `out`'s bytes of file `handle` from `at`: how many there were.
pub(crate) fn read_file(
    os: &mut Os<'_>,
    handle: u32,
    at: u32,
    out: &mut [u8],
) -> Result<usize, Fail> {
    let count = crate::len32(out.len());
    let left = os.below_supervisor_stack(count, |os, buffer| {
        let mut regs = Regs::default();
        regs.r[..5].copy_from_slice(&[READ_AT, handle, buffer, count, at]);
        os.perform(X | GBPB, &mut regs)?;
        let read = count.saturating_sub(regs.r[3]) as usize;
        os.read_bytes(buffer, &mut out[..read])?;
        Ok(read)
    })?;
    Ok(left)
}

/// An indirected item to be copied into the workspace: where the block holds
/// its pointer, where in the data it is, and its bytes.
struct Item {
    pointer: u32,
    from: u32,
    length: u32,
}

/// What an entry of `size` bytes holds that its loading changes: its
/// indirected items, in the order they are copied, and where the block
/// holds the flags of the title or icons that name a font.
fn plan(os: &mut Os<'_>, data: Data, size: u32) -> Result<(Vec<Item>, Vec<u32>), Fail> {
    let (mut items, mut fonts, mut strings) = (Vec::new(), Vec::new(), Vec::new());
    if size < DEFINITION {
        return Ok((items, fonts));
    }
    let icons = data
        .word(os, ICON_COUNT)?
        .min((size - DEFINITION) / icon::BYTES)
        .min(crate::len32(ICONS_MOST));
    let places = core::iter::once((TITLE_FLAGS, TITLE_DATA)).chain((0..icons).map(|n| {
        let at = DEFINITION + n * icon::BYTES;
        (at + icon::FLAGS_AT, at + icon::DATA_AT)
    }));
    for (flags_at, data_at) in places {
        let flags = data.word(os, flags_at)?;
        if flags & flag::FONT != 0 && !tairix_util::fallible::push(&mut fonts, flags_at) {
            return Err(os.no_memory());
        }
        if flags & flag::INDIRECTED == 0 {
            continue;
        }
        let text = flags & flag::TEXT != 0;
        let [from, validation, length] = data.words(os, data_at)?;
        if length != 0 && (text || flags & flag::SPRITE != 0) {
            let item = Item {
                pointer: data_at,
                from,
                length,
            };
            tairix_util::fallible::try_push(&mut items, item).map_err(|_| os.no_memory())?;
        }
        if text && validation.cast_signed() > 0 {
            if !tairix_util::fallible::push(&mut strings, items.len()) {
                return Err(os.no_memory());
            }
            let item = Item {
                pointer: data_at + 4,
                from: validation,
                length: 0,
            };
            tairix_util::fallible::try_push(&mut items, item).map_err(|_| os.no_memory())?;
        }
    }
    measure(&mut items, &mut strings, |from| data.stop(os, from, size))?;
    Ok((items, fonts))
}

/// `Wimp_OpenTemplate`: R1's file opened to load windows from, the one open
/// before closed first, as RISC OS 5 closes it.
pub(crate) fn open(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    close_open(os)?;
    let mut find = Regs::default();
    find.r[..2].copy_from_slice(&[OPEN_TO_READ, regs.r[1]]);
    os.perform(X | FIND, &mut find)?;
    let handle = find.r[0];
    crate::with(os, |wimp| wimp.template = Some(handle))
}

/// `Wimp_CloseTemplate`: the file open closed, where one is.
pub(crate) fn close(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    close_open(os)
}

/// The template file open closed, where one is.
pub(crate) fn close_open(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some(handle) = crate::with(os, |wimp| wimp.template.take())? else {
        return Ok(());
    };
    let mut find = Regs::default();
    find.r[1] = handle;
    os.perform(X | FIND, &mut find)
}

/// `Wimp_LoadTemplate`: the first entry from R6's place, the index's start
/// for nought, whose name R5's pattern matches; its name written to R5 and
/// R6 the next entry's place, nought where none matched. Where R1 is nought
/// or less, R1 and R2 are the bytes its data and its indirected items take;
/// else its data is read to R1, its indirected items copied into the
/// workspace from R2 to R3, R2 then past them, and its fonts found and
/// counted in R4's array.
pub(crate) fn load(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = crate::with(os, |wimp| wimp.template)?.unwrap_or(NO_FILE);
    let (pattern, _) = os.read_until(regs.r[5], PATTERN_MOST, |b| b < b' ')?;
    let from = if regs.r[6] == 0 { HEADER } else { regs.r[6] };
    let Some((entry, next)) = find(os, handle, &pattern, from)? else {
        regs.r[6] = 0;
        return Ok(());
    };
    os.write_bytes(regs.r[5], entry.given())?;
    regs.r[6] = next;
    if regs.r[1].cast_signed() <= 0 {
        let source = Data::File {
            handle,
            at: entry.at,
        };
        let (items, _) = plan(os, source, entry.size)?;
        regs.r[1] = entry.size;
        regs.r[2] = items
            .iter()
            .fold(0u32, |total, item| total.saturating_add(item.length));
        return Ok(());
    }
    let block = regs.r[1];
    let mut read = Regs::default();
    read.r[..5].copy_from_slice(&[READ_AT, handle, block, entry.size, entry.at]);
    os.perform(X | GBPB, &mut read)?;
    if read.r[3] != 0 {
        return Err(os.own_error(crate::own, TEMPLATE_END, &[]));
    }
    let (items, fonts) = plan(os, Data::Buffer(block), entry.size)?;
    let (workspace, end) = (regs.r[2], regs.r[3]);
    let needed = items.iter().map(|item| u64::from(item.length)).sum::<u64>();
    if needed > u64::from(end.saturating_sub(workspace)) {
        return Err(os.own_error(crate::own, NO_TEMPLATE_ROOM, &[]));
    }
    if !fonts.is_empty() && regs.r[4] == NONE {
        return Err(os.own_error(crate::own, UNBOUND_FONT, &[]));
    }
    let mut at = workspace;
    for item in &items {
        os.copy_bytes(block.wrapping_add(item.from), at, item.length)?;
        os.write_word(block + item.pointer, at)?;
        at += item.length;
    }
    regs.r[2] = at;
    if fonts.is_empty() {
        return Ok(());
    }
    let mut header = [0; 4];
    let table = if read_file(os, handle, 0, &mut header)? == header.len() {
        u32::from_le_bytes(header)
    } else {
        NONE
    };
    let mut found = [None; 256];
    for flags_at in fonts {
        bind_font(os, (handle, table), block + flags_at, regs.r[4], &mut found)?;
    }
    Ok(())
}

/// The first entry of file `handle`'s index from `from` that `pattern`
/// matches: it, and the next entry's place; none where the index ends first.
fn find(
    os: &mut Os<'_>,
    handle: u32,
    pattern: &[u8],
    from: u32,
) -> Result<Option<(Entry, u32)>, Fail> {
    let mut chunk = [0; (ENTRY * ENTRIES_AT_ONCE) as usize];
    let mut at = from;
    loop {
        let read = read_file(os, handle, at, &mut chunk)?;
        let mut parsed = 0;
        while parsed + 4 <= read {
            if chunk[parsed..parsed + 4] == [0; 4] {
                return Ok(None);
            }
            if parsed + ENTRY as usize > read {
                break;
            }
            let entry = Entry::of(&chunk[parsed..parsed + ENTRY as usize]);
            parsed += ENTRY as usize;
            if tairix_obey::name::matches(pattern, entry.name()) {
                return Ok(Some((entry, at + crate::len32(parsed))));
            }
        }
        if read < chunk.len() {
            return Err(os.own_error(crate::own, TEMPLATE_END, &[]));
        }
        at += crate::len32(parsed);
    }
}

/// The font the flags at `flags_at` name by number given its handle: one
/// already `found` this load, or one found from file `handle`'s font table
/// at `table` and counted in the array at `array`.
fn bind_font(
    os: &mut Os<'_>,
    (handle, table): (u32, u32),
    flags_at: u32,
    array: u32,
    found: &mut [Option<u8>; 256],
) -> Result<(), Fail> {
    let flags = os.read_word(flags_at)?;
    let number = flags >> flag::FONT_HANDLE_SHIFT;
    if let Some(font) = found[number as usize] {
        return os.write_word(flags_at, naming(flags, font));
    }
    if number == 0 || table == NONE {
        return Err(os.own_error(crate::own, UNBOUND_FONT, &[]));
    }
    let mut entry = [0; FONT as usize];
    let place = table.wrapping_add((number - 1) * FONT);
    if read_file(os, handle, place, &mut entry)? < entry.len() {
        return Err(os.own_error(crate::own, TEMPLATE_END, &[]));
    }
    let size =
        |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]);
    let (across, down) = (size(0), size(4));
    let name = &entry[FONT_NAME as usize..];
    let name = &name[..name.iter().position(|&b| b < b' ').unwrap_or(name.len())];
    let font = os.with_text(name, 0, |os, name| {
        let mut find = Regs::default();
        find.r[..6].copy_from_slice(&[0, name, across, down, 0, 0]);
        os.perform(X | FIND_FONT, &mut find)?;
        Ok(find.r[0])
    })?;
    let font = (font & 0xFF) as u8;
    found[number as usize] = Some(font);
    os.write_word(flags_at, naming(flags, font))?;
    let count_at = array.wrapping_add(u32::from(font));
    let mut count = [0];
    os.read_bytes(count_at, &mut count)?;
    os.write_bytes(count_at, &[count[0].wrapping_add(1)])
}

/// Icon `flags` naming font handle `font` in place of what they named.
fn naming(flags: u32, font: u8) -> u32 {
    flags & !(0xFF << flag::FONT_HANDLE_SHIFT) | u32::from(font) << flag::FONT_HANDLE_SHIFT
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{measure, Item, Stop};

    #[test]
    fn strings_are_measured_in_one_pass_however_many_items_share_them() {
        const END: u32 = 100;
        let mut asked = Vec::new();
        // A terminator at 4, then none before the data's end.
        let stop_of = |from: u32| {
            asked.push(from);
            Ok(if from <= 4 {
                Stop::Terminator(4)
            } else {
                Stop::Ran(END.max(from))
            })
        };
        let mut items: Vec<Item> = [10, 0, 2, 10, 3, 50, 0, 120]
            .into_iter()
            .map(|from| Item {
                pointer: 0,
                from,
                length: 0,
            })
            .collect();
        let mut strings: Vec<usize> = (0..items.len()).collect();
        measure(&mut items, &mut strings, stop_of).expect("measured");
        let lengths: Vec<u32> = items.iter().map(|item| item.length).collect();
        assert_eq!(lengths, [90, 5, 3, 90, 2, 50, 5, 0]);
        assert_eq!(asked, [0, 10], "each part of the data read once");
    }
}
