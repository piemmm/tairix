//! Fixed-size ADFS directories: the 1280-byte old format (S/M/L) and
//! the 2048-byte new format (D/E/F).
//!
//! A fixed directory is a header (`sequence` byte plus a `Hugo`/`Nick`
//! marker), an array of 26-byte entries terminated by a zero name byte,
//! and a footer repeating the sequence byte and marker around the parent
//! pointer, directory name, and a check byte. Entries are kept in
//! case-insensitive sorted order. References: J.G. Harston, "Acorn 8-Bit
//! ADFS Filesystem Structure" (mdfs.net) and G. Holdsworth, "Guide To
//! Disc Formats".
//!
//! All logic here is pure in-memory buffer manipulation; the caller
//! reads and writes the directory bytes through the map engines.

use crate::bytes::{get_u24, get_u32, put_u24, put_u32};
use crate::record::DIR_MARKERS;
use crate::{Fault, Structure};
use tairix_abi::driver::rtc::bin_to_bcd;
use tairix_fsmeta::preset::acorn;

/// What a directory failing its checks is.
const BROKEN: Fault = Fault::Broken(Structure::Directory);

/// Byte size of an old-format directory (`u32` form first, as for the new).
pub const OLD_DIR_SIZE_U32: u32 = 1280;

/// Byte size of an old-format directory.
pub const OLD_DIR_SIZE: usize = OLD_DIR_SIZE_U32 as usize;
/// Byte size of a new-format directory (`u32` form first so the byte
/// form derives from it losslessly).
pub const NEW_DIR_SIZE_U32: u32 = 2048;

/// Byte size of a new-format directory.
pub const NEW_DIR_SIZE: usize = NEW_DIR_SIZE_U32 as usize;
/// Byte size of one directory entry.
pub const ENTRY_SIZE: usize = 26;
/// Entries start after the 5-byte header.
pub const ENTRIES_OFFSET: usize = 5;
/// Maximum name length in a fixed directory.
pub const FIXED_NAME_LEN: usize = 10;

/// Longest object name any ADFS directory format carries (big
/// directories; fixed directories stop at 10).
pub const MAX_NAME_LEN: usize = 255;

/// One directory object, format-independent.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Object {
    /// Object name bytes (case-preserved, high bits stripped).
    pub name: [u8; MAX_NAME_LEN],
    /// Live length of `name`.
    pub name_len: usize,
    /// RISC OS load address (or filetype + datestamp high bits).
    pub load: u32,
    /// RISC OS execution address (or datestamp low word).
    pub exec: u32,
    /// Object length in bytes.
    pub size: u32,
    /// Indirect disc address (new map) or start sector (old map).
    pub indaddr: u32,
    /// The canonical `acorn.attr` bits, whatever layout the directory
    /// stores them in.
    pub attr: u16,
}

impl Object {
    /// An empty object with the given name.
    ///
    /// # Errors
    ///
    /// [`Fault::NameTooLong`] if the name is empty or longer
    /// than [`MAX_NAME_LEN`].
    pub fn named(name: &[u8]) -> Result<Self, Fault> {
        Self {
            name: [0; MAX_NAME_LEN],
            name_len: 0,
            load: 0,
            exec: 0,
            size: 0,
            indaddr: 0,
            attr: 0,
        }
        .renamed(name)
    }

    /// This object under `name`, every other field kept.
    ///
    /// # Errors
    ///
    /// [`Fault::NameTooLong`] if the name is empty or longer
    /// than [`MAX_NAME_LEN`].
    pub fn renamed(&self, name: &[u8]) -> Result<Self, Fault> {
        if name.is_empty() || name.len() > MAX_NAME_LEN {
            return Err(Fault::NameTooLong);
        }
        let mut object = *self;
        object.name = [0; MAX_NAME_LEN];
        object.name[..name.len()].copy_from_slice(name);
        object.name_len = name.len();
        Ok(object)
    }

    /// The object's live name bytes.
    #[must_use]
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    /// Whether the object is a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.attr & acorn::ATTR_DIRECTORY != 0
    }
}

/// Whether the entries `entry` yields for `0..count` stand in strictly
/// ascending `FileCore` order ([`acorn::name_order`]), as every directory
/// must: RISC OS reports any other as broken, and a listing resumes by binary
/// search on it.
///
/// # Errors
///
/// Whatever `entry` reports.
pub fn entries_in_order<E>(
    count: u32,
    mut entry: impl FnMut(u32) -> Result<Option<Object>, E>,
) -> Result<bool, E> {
    let mut before: Option<Object> = None;
    for index in 0..count {
        let Some(object) = entry(index)? else {
            break;
        };
        if before.as_ref().is_some_and(|earlier| {
            acorn::name_order(earlier.name(), object.name()) != core::cmp::Ordering::Less
        }) {
            return Ok(false);
        }
        before = Some(object);
    }
    Ok(true)
}

/// The two fixed directory sizes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FixedFormat {
    /// 1280-byte, 47-entry directories (`Hugo` only).
    Old,
    /// 2048-byte, 77-entry directories (`Hugo` or `Nick`).
    New,
}

impl FixedFormat {
    /// Directory size in bytes.
    #[must_use]
    pub const fn size(self) -> usize {
        match self {
            Self::Old => OLD_DIR_SIZE,
            Self::New => NEW_DIR_SIZE,
        }
    }

    /// Directory size in bytes, as a disc address counts them.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Old => OLD_DIR_SIZE_U32,
            Self::New => NEW_DIR_SIZE_U32,
        }
    }

    /// Maximum number of entries.
    #[must_use]
    pub fn capacity(self) -> usize {
        match self {
            Self::Old => 47,
            Self::New => 77,
        }
    }

    /// Offset of the footer's end-of-entries marker byte.
    fn tail(self) -> usize {
        match self {
            Self::Old => OLD_DIR_SIZE - 0x35,
            Self::New => NEW_DIR_SIZE - 0x29,
        }
    }

    /// Offset of the 3-byte parent pointer.
    fn parent_at(self) -> usize {
        match self {
            Self::Old => 0x4D6,
            Self::New => 0x7DA,
        }
    }

    /// Offset of the 10-byte directory name.
    fn name_at(self) -> usize {
        match self {
            Self::Old => 0x4CC,
            Self::New => 0x7F0,
        }
    }

    /// Offset of the 19-byte directory title.
    fn title_at(self) -> usize {
        match self {
            Self::Old => 0x4D9,
            Self::New => 0x7DD,
        }
    }
}

/// A fixed-size directory staged in memory.
pub struct FixedDir {
    /// Raw directory bytes (only the first `format.size()` are live).
    pub data: [u8; NEW_DIR_SIZE],
    /// Which fixed format the buffer holds.
    pub format: FixedFormat,
    /// Whether the disc copy holds entries past its end marker. The check
    /// byte does not cover them, so such a directory is never written back.
    pub stranded: bool,
}

impl FixedDir {
    /// Wrap and validate directory bytes, listing any entries left past the
    /// end marker after the others when they continue the directory's order.
    ///
    /// # Errors
    ///
    /// The directory broken if the markers, sequence bytes, end
    /// marker, or check byte are inconsistent.
    pub fn parse(data: &[u8; NEW_DIR_SIZE], format: FixedFormat) -> Result<Self, Fault> {
        let mut dir = Self {
            data: *data,
            format,
            stranded: false,
        };
        dir.validate()?;
        dir.adopt_stranded();
        Ok(dir)
    }

    /// Move the occupied slots past the end marker up behind the live
    /// entries, when the whole run then stands in order; otherwise list
    /// only what the end marker bounds.
    fn adopt_stranded(&mut self) {
        let count = self.count();
        let mut adopted = Self {
            data: self.data,
            format: self.format,
            stranded: true,
        };
        let mut live = count;
        for index in count + 1..self.format.capacity() {
            let at = ENTRIES_OFFSET + index * ENTRY_SIZE;
            if self.data[at] == 0 {
                continue;
            }
            let to = ENTRIES_OFFSET + live * ENTRY_SIZE;
            adopted.data[to..to + ENTRY_SIZE].copy_from_slice(&self.data[at..at + ENTRY_SIZE]);
            live += 1;
        }
        if live == count {
            return;
        }
        self.stranded = true;
        let entries_end = ENTRIES_OFFSET + self.format.capacity() * ENTRY_SIZE;
        adopted.data[ENTRIES_OFFSET + live * ENTRY_SIZE..entries_end].fill(0);
        // A fixed directory holds at most 77 entries.
        let ordered = entries_in_order(u32::try_from(live).unwrap_or(u32::MAX), |index| {
            Ok::<_, core::convert::Infallible>(adopted.entry(index as usize))
        });
        if ordered == Ok(true) {
            let size = self.format.size();
            adopted.data[size - 1] = adopted.check_byte();
            self.data = adopted.data;
        }
    }

    fn validate(&self) -> Result<(), Fault> {
        let size = self.format.size();
        let marker = &self.data[1..5];
        let allowed = match self.format {
            FixedFormat::Old => marker == DIR_MARKERS[0],
            FixedFormat::New => DIR_MARKERS.iter().any(|known| marker == *known),
        };
        if !allowed {
            return Err(BROKEN);
        }
        // Head and tail must agree on the marker and sequence number.
        if self.data[0] != self.data[size - 6] || marker != &self.data[size - 5..size - 1] {
            return Err(BROKEN);
        }
        if self.data[self.format.tail()] != 0 {
            return Err(BROKEN);
        }
        // A directory must terminate its entry list.
        let count = self.count();
        if count > self.format.capacity() {
            return Err(BROKEN);
        }
        // A fixed directory holds at most 77 entries.
        let count = u32::try_from(count).map_err(|_| BROKEN)?;
        let ordered = entries_in_order(count, |index| {
            Ok::<_, core::convert::Infallible>(self.entry(index as usize))
        });
        if ordered != Ok(true) {
            return Err(BROKEN);
        }
        // Entry names use printable bytes; a check byte of zero is
        // "unchecked" (always written so by 8-bit ADFS on old
        // directories).
        let check = self.data[size - 1];
        if check != 0 && check != self.check_byte() {
            return Err(BROKEN);
        }
        Ok(())
    }

    /// Number of live entries.
    #[must_use]
    pub fn count(&self) -> usize {
        let mut count = 0;
        while count < self.format.capacity() {
            let at = ENTRIES_OFFSET + count * ENTRY_SIZE;
            if self.data[at] == 0 {
                break;
            }
            count += 1;
        }
        count
    }

    /// Decode the entry at `index`, if it is live.
    #[must_use]
    pub fn entry(&self, index: usize) -> Option<Object> {
        if index >= self.format.capacity() {
            return None;
        }
        let at = ENTRIES_OFFSET + index * ENTRY_SIZE;
        if self.data[at] == 0 {
            return None;
        }
        let raw = &self.data[at..at + ENTRY_SIZE];
        let mut object = Object {
            name: [0; MAX_NAME_LEN],
            name_len: 0,
            load: get_u32(raw, 10),
            exec: get_u32(raw, 14),
            size: get_u32(raw, 18),
            indaddr: get_u24(raw, 22),
            attr: 0,
        };
        for (i, &byte) in raw[..FIXED_NAME_LEN].iter().enumerate() {
            let ch = byte & 0x7F;
            if ch < 0x20 {
                break;
            }
            object.name[i] = ch;
            object.name_len = i + 1;
        }
        object.attr = match self.format {
            FixedFormat::Old => {
                let mut attr = 0u16;
                for (bit, &byte) in raw[..9].iter().enumerate() {
                    if byte & 0x80 != 0 {
                        attr |= 1 << bit;
                    }
                }
                attr
            }
            FixedFormat::New => acorn::attr_from_filecore(raw[25]),
        };
        Some(object)
    }

    /// Encode `object` into the entry slot at `index`.
    fn set_entry(&mut self, index: usize, object: &Object) {
        let at = ENTRIES_OFFSET + index * ENTRY_SIZE;
        let seq = self.data[0];
        let format = self.format;
        let raw = &mut self.data[at..at + ENTRY_SIZE];
        raw.fill(0);
        let name_len = object.name_len.min(FIXED_NAME_LEN);
        raw[..name_len].copy_from_slice(&object.name[..name_len]);
        if name_len < FIXED_NAME_LEN {
            raw[name_len] = 0x0D;
        }
        put_u32(raw, 10, object.load);
        put_u32(raw, 14, object.exec);
        put_u32(raw, 18, object.size);
        put_u24(raw, 22, object.indaddr & 0x00FF_FFFF);
        match format {
            FixedFormat::Old => {
                for (bit, byte) in raw.iter_mut().enumerate().take(9) {
                    if object.attr & (1 << bit) != 0 {
                        *byte |= 0x80;
                    }
                }
                raw[25] = seq;
            }
            FixedFormat::New => {
                raw[25] = acorn::attr_to_filecore(object.attr);
            }
        }
    }

    /// Find the entry named `name`, returning its index and object.
    #[must_use]
    pub fn find(&self, name: &[u8]) -> Option<(usize, Object)> {
        for index in 0..self.format.capacity() {
            let object = self.entry(index)?;
            if acorn::names_match(object.name(), name) {
                return Some((index, object));
            }
        }
        None
    }

    /// The parent directory's indirect disc address / start sector.
    #[must_use]
    pub fn parent(&self) -> u32 {
        get_u24(&self.data, self.format.parent_at())
    }

    /// Repoint the directory's parent and reseal.
    pub fn set_parent(&mut self, parent: u32) {
        put_u24(
            &mut self.data,
            self.format.parent_at(),
            parent & 0x00FF_FFFF,
        );
        self.seal();
    }

    /// Insert `object`, keeping entries sorted, and reseal the
    /// directory.
    ///
    /// # Errors
    ///
    /// * [`Fault::Exists`] if a same-named entry exists.
    /// * [`Fault::DirectoryFull`] if the directory is full.
    pub fn insert(&mut self, object: &Object) -> Result<(), Fault> {
        if self.find(object.name()).is_some() {
            return Err(Fault::Exists);
        }
        let count = self.count();
        if count == self.format.capacity() {
            return Err(Fault::DirectoryFull);
        }
        let mut index = 0;
        while index < count {
            let existing = self.entry(index).ok_or(BROKEN)?;
            if acorn::name_order(object.name(), existing.name()) == core::cmp::Ordering::Less {
                break;
            }
            index += 1;
        }
        // Shift the tail up one slot.
        let from = ENTRIES_OFFSET + index * ENTRY_SIZE;
        let to = ENTRIES_OFFSET + count * ENTRY_SIZE;
        self.data.copy_within(from..to, from + ENTRY_SIZE);
        self.set_entry(index, object);
        self.seal();
        Ok(())
    }

    /// Remove the entry at `index` and reseal the directory.
    pub fn remove(&mut self, index: usize) {
        let count = self.count();
        if index >= count {
            return;
        }
        let from = ENTRIES_OFFSET + (index + 1) * ENTRY_SIZE;
        let to = ENTRIES_OFFSET + count * ENTRY_SIZE;
        self.data.copy_within(from..to, from - ENTRY_SIZE);
        let last = ENTRIES_OFFSET + (count - 1) * ENTRY_SIZE;
        self.data[last..last + ENTRY_SIZE].fill(0);
        self.seal();
    }

    /// Replace the entry at `index` with `object` (same name slot) and
    /// reseal the directory.
    pub fn update(&mut self, index: usize, object: &Object) {
        self.set_entry(index, object);
        self.seal();
    }

    /// Bump the sequence number and refresh the check byte after a
    /// mutation.
    fn seal(&mut self) {
        let size = self.format.size();
        let seq = bcd_increment(self.data[0]);
        self.data[0] = seq;
        self.data[size - 6] = seq;
        self.data[size - 1] = self.check_byte();
    }

    /// Compute the directory check byte (the `ror13` accumulation) over the
    /// entries the end marker bounds and the footer.
    #[must_use]
    pub fn check_byte(&self) -> u8 {
        let size = self.format.size();
        let used = ENTRIES_OFFSET + self.count() * ENTRY_SIZE;
        let mut check = accumulate_words(&self.data[..used], 0);
        // Skip the end-of-entries marker, then take the footer words up
        // to (not including) the final word holding the check byte.
        let tail = self.format.tail() + 1;
        check = accumulate_words(&self.data[tail..size - 4], check);
        fold_check(check)
    }

    /// Build an empty directory named and titled `name`, with parent
    /// `parent`, marked `marker`, a name or title shorter than its field
    /// ended as `end` says.
    #[must_use]
    pub fn initialise(
        format: FixedFormat,
        marker: [u8; 4],
        name: &[u8],
        parent: u32,
        end: NameEnd,
    ) -> Self {
        let mut dir = Self {
            data: [0; NEW_DIR_SIZE],
            format,
            stranded: false,
        };
        let size = format.size();
        dir.data[1..5].copy_from_slice(&marker);
        dir.data[size - 5..size - 1].copy_from_slice(&marker);
        for (at, field) in [
            (format.name_at(), FIXED_NAME_LEN),
            (format.title_at(), TITLE_LEN),
        ] {
            let len = name.len().min(field);
            dir.data[at..at + len].copy_from_slice(&name[..len]);
            if len < field && end == NameEnd::Return {
                dir.data[at + len] = 0x0D;
            }
        }
        put_u24(&mut dir.data, format.parent_at(), parent & 0x00FF_FFFF);
        dir.data[size - 1] = dir.check_byte();
        dir
    }
}

/// What follows a directory's name or title shorter than its field.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NameEnd {
    /// A carriage return, then zeros.
    Return,
    /// Zeros alone, as `FileCore_FloppyStructure` leaves its root's.
    Zeros,
}

/// The bytes a fixed directory's title holds.
const TITLE_LEN: usize = 19;

/// Rotate `value` right by 13 bits — the directory check accumulator.
fn ror13(value: u32) -> u32 {
    value.rotate_right(13)
}

/// Accumulate a byte region: little-endian whole words first, then any
/// trailing bytes individually.
#[must_use]
pub fn accumulate_words(region: &[u8], mut check: u32) -> u32 {
    let (chunks, remainder) = region.as_chunks::<4>();
    for word in chunks {
        check = get_u32(word, 0) ^ ror13(check);
    }
    for &byte in remainder {
        check = u32::from(byte) ^ ror13(check);
    }
    check
}

/// Accumulate individual bytes (used where a region must not be
/// word-grouped).
#[must_use]
pub fn accumulate_bytes(region: &[u8], mut check: u32) -> u32 {
    for &byte in region {
        check = u32::from(byte) ^ ror13(check);
    }
    check
}

/// Fold the accumulated word into the final check byte.
#[must_use]
pub fn fold_check(check: u32) -> u8 {
    ((check ^ (check >> 8) ^ (check >> 16) ^ (check >> 24)) & 0xFF) as u8
}

/// Increment a binary-coded-decimal sequence number, wrapping at 100.
#[must_use]
pub fn bcd_increment(value: u8) -> u8 {
    // A nibble past nine reads as its value, so a sequence byte that is not
    // BCD still steps.
    let next = (value >> 4) * 10 + (value & 0x0F) + 1;
    bin_to_bcd(next).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{bcd_increment, FixedDir, FixedFormat, NameEnd};
    use crate::record::DIR_MARKERS;

    #[test]
    fn a_directory_is_marked_and_named_as_its_maker_asks() {
        let dir = FixedDir::initialise(
            FixedFormat::Old,
            *DIR_MARKERS[1],
            b"$",
            0x203,
            NameEnd::Zeros,
        );
        assert_eq!(&dir.data[1..5], b"Nick");
        assert_eq!(&dir.data[0x4CC..0x4CE], b"$\0", "zero padded");
        assert_eq!(dir.parent(), 0x203);
        let dir = FixedDir::initialise(FixedFormat::New, *DIR_MARKERS[0], b"$", 2, NameEnd::Return);
        assert_eq!(&dir.data[1..5], b"Hugo");
        assert_eq!(&dir.data[0x7F0..0x7F2], b"$\r", "ended with a return");
        assert_eq!(&dir.data[0x7DD..0x7DF], b"$\r");
    }

    #[test]
    fn a_sequence_number_steps_in_decimal_and_wraps_after_ninety_nine() {
        assert_eq!(bcd_increment(0x00), 0x01);
        assert_eq!(bcd_increment(0x09), 0x10, "a carry into the tens");
        assert_eq!(bcd_increment(0x98), 0x99);
        assert_eq!(bcd_increment(0x99), 0x00, "wrapped after ninety-nine");
        assert_eq!(
            bcd_increment(0x0A),
            0x11,
            "a nibble past nine read as its value"
        );
        assert_eq!(bcd_increment(0xFF), 0x00);
    }
}
