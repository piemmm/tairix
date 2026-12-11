//! Where a member's bytes are and how they are read (`plans/ARCHIVES.md`
//! §3): in the archive, stored or compressed, or written since and waiting in
//! the staging file.
//!
//! A compressed member is read through a decoder, and a cursor keeps one
//! decoding where the last read stopped, so a member read through in order
//! is decoded once. As a decoder passes a deflate or bzip2 member's blocks it
//! notes places to resume from, each with the member's check taken over
//! every byte before it, so a read anywhere decodes on from the nearest
//! place before it rather than from the member's start (`crate::places`).
//! Each member's check — its CRC — is held to the bytes once a decoder
//! reaches its end, and a member whose bytes do not match is refused rather
//! than served.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::volume::{ARCHIVE_REGION, ARCHIVE_STAGING};
use tairix_abi::DriverError;
use tairix_compress::inflate::Checkpoint;
use tairix_compress::{arc, bzip2, implode};
use tairix_dfs::image::{Layout, TRACK_LEN};
use tairix_fsserve::VolumeAccess;

use crate::places::{Keeps, Place, PlaceBudget, Places, WINDOWED_SPAN};
use crate::region::{ByteInput, Input, Regions};
use crate::step::{self, Bunzip, BunzipStep, Mark};

/// How a member's bytes are kept in the archive.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Coding {
    /// As they are.
    Stored,
    /// DEFLATE (RFC 1951), `packed` bytes of it.
    Deflate {
        /// The compressed length.
        packed: u64,
    },
    /// One bzip2 stream, `packed` bytes of it.
    Bzip2 {
        /// The compressed length.
        packed: u64,
    },
    /// One of the ARC family's methods, `packed` bytes of it, the stream
    /// proper after the first `skip` of them: a Spark or `ArcFS` member.
    Arc {
        /// The coded length, `skip` included.
        packed: u64,
        /// The bytes of the member's own ahead of its stream: Spark's code
        /// width.
        skip: u8,
        /// How the stream is coded.
        method: arc::Method,
    },
    /// PKZIP's imploding, `packed` bytes of it, as `flags` say: a zip
    /// member.
    Imploded {
        /// The compressed length.
        packed: u64,
        /// Its dictionary and trees.
        flags: implode::Flags,
    },
    /// At `at` of the decoded stream the whole archive is: a member of a
    /// compressed tar, or a lone compressed file.
    Stream,
    /// RAR entry `entry`, read through the archive's RAR reader.
    Rar {
        /// Its index among the archive's entries.
        entry: u32,
    },
    /// As they are, on side `side` of a disc image laid out as `layout`: `at`
    /// counts along that side, and what lies past the image's end is a
    /// sector dump's unrecorded tail, read as zeros.
    Disc {
        /// How the image holds its sides.
        layout: Layout,
        /// The side.
        side: u8,
    },
    /// Not readable, for the reason given — an encryption, or a method this
    /// driver does not decode — its `packed` coded bytes kept as they are.
    Refused {
        /// Why its bytes are not read.
        why: DriverError,
        /// The coded length.
        packed: u64,
    },
}

/// What a member's bytes are checked against once read whole.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Check {
    /// Nothing.
    None,
    /// Their CRC-32 (IEEE).
    Crc32(u32),
    /// Their CRC-16/ARC.
    Crc16(u16),
}

/// A member's check, taken over its bytes as they are decoded.
#[derive(Copy, Clone)]
enum Sum {
    None,
    Crc32(tairix_crc32::Crc32),
    Crc16(u16),
}

impl Sum {
    const fn of(check: Check) -> Self {
        match check {
            Check::None => Self::None,
            Check::Crc32(_) => Self::Crc32(tairix_crc32::Crc32::new()),
            Check::Crc16(_) => Self::Crc16(0),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => crc.update(bytes),
            Self::Crc16(crc) => *crc = tairix_crc16::update(*crc, bytes),
        }
    }

    /// Whether the bytes taken match `check`.
    fn holds(self, check: Check) -> bool {
        match (self, check) {
            (Self::None, Check::None) => true,
            (Self::Crc32(crc), Check::Crc32(expected)) => crc.finish() == expected,
            (Self::Crc16(crc), Check::Crc16(expected)) => crc == expected,
            _ => false,
        }
    }
}

/// What stands in the archive ahead of a member's bytes, where its record
/// does not say where they start.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Lead {
    /// Nothing: `at` is where they start.
    None,
    /// A zip local header at `at`, whose name and extra field they follow.
    ZipLocal,
}

/// A member's bytes in the archive.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Archived {
    /// Where its stored or compressed bytes start, or what leads them does.
    pub(crate) at: u64,
    pub(crate) lead: Lead,
    /// How many bytes it holds, decoded.
    pub(crate) len: u64,
    pub(crate) coding: Coding,
    pub(crate) check: Check,
}

impl Archived {
    /// How many bytes it takes in the archive.
    pub(crate) const fn packed(&self) -> u64 {
        match self.coding {
            Coding::Stored | Coding::Stream | Coding::Rar { .. } | Coding::Disc { .. } => self.len,
            Coding::Deflate { packed }
            | Coding::Bzip2 { packed }
            | Coding::Arc { packed, .. }
            | Coding::Imploded { packed, .. }
            | Coding::Refused { packed, .. } => packed,
        }
    }
}

/// Where `len` bytes from `offset` of a member at `at` of `side` of a disc
/// image laid out as `layout` lie in the image: a run for each track they
/// cross. A run past what an offset can name is not given, so a caller
/// reading them all finds the bytes short.
pub(crate) fn on_disc(
    layout: Layout,
    side: u8,
    at: u64,
    offset: u64,
    len: u64,
) -> impl Iterator<Item = (u64, u64)> {
    let track = TRACK_LEN as u64;
    let mut done = 0;
    core::iter::from_fn(move || {
        if done >= len {
            return None;
        }
        let place = usize::try_from(at.checked_add(offset)?.checked_add(done)?).ok()?;
        let into = u64::try_from(place % TRACK_LEN).ok()?;
        let step = (len - done).min(track - into);
        let image = layout.image_offset(usize::from(side), place);
        done += step;
        Some((u64::try_from(image).ok()?, step))
    })
}

/// One run of a staged file: `len` of its bytes, from the file offset it is
/// keyed by, kept at `at` of the staging file.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Run {
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// A file written since the archive was read: its length, and the runs of
/// it the staging file holds; what no run covers reads as zeros.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Staged {
    pub(crate) len: u64,
    pub(crate) runs: BTreeMap<u64, Run>,
}

impl Staged {
    /// A file of `len` bytes, every one of them at `at` of the staging file
    /// on.
    pub(crate) fn whole(at: u64, len: u64) -> Result<Self, DriverError> {
        let mut staged = Self::default();
        staged.wrote(0, len, at)?;
        Ok(staged)
    }

    /// Note that bytes `offset..offset + len` of the file now lie at `at` of
    /// the staging file, which shadows whatever run held them before.
    pub(crate) fn wrote(&mut self, offset: u64, len: u64, at: u64) -> Result<(), DriverError> {
        let end = offset
            .checked_add(len)
            .ok_or(DriverError::LengthOutOfRange)?;
        if len == 0 {
            return Ok(());
        }
        self.cut(offset, end);
        // A write that carries on from the run before it, in the file and in
        // the staging file alike, lengthens that run.
        let merged = self
            .runs
            .range_mut(..offset)
            .next_back()
            .filter(|(&start, run)| start + run.len == offset && run.at + run.len == at)
            .map(|(_, run)| run.len += len)
            .is_some();
        if !merged {
            self.runs.insert(offset, Run { at, len });
        }
        self.len = self.len.max(end);
        Ok(())
    }

    /// Take `start..end` of the file out of every run, splitting a run that
    /// spans it.
    fn cut(&mut self, start: u64, end: u64) {
        if let Some((&before, run)) = self.runs.range(..start).next_back() {
            let run = *run;
            let run_end = before + run.len;
            if run_end > start {
                self.runs.insert(
                    before,
                    Run {
                        at: run.at,
                        len: start - before,
                    },
                );
                if run_end > end {
                    self.runs.insert(
                        end,
                        Run {
                            at: run.at + (end - before),
                            len: run_end - end,
                        },
                    );
                }
            }
        }
        let inside: Vec<u64> = self.runs.range(start..end).map(|(&at, _)| at).collect();
        for key in inside {
            if let Some(run) = self.runs.remove(&key) {
                let run_end = key + run.len;
                if run_end > end {
                    self.runs.insert(
                        end,
                        Run {
                            at: run.at + (end - key),
                            len: run_end - end,
                        },
                    );
                }
            }
        }
    }

    /// Cut the file to `len` bytes, or extend it with zeros.
    pub(crate) fn truncate(&mut self, len: u64) {
        if len < self.len {
            self.cut(len, u64::MAX);
        }
        self.len = len;
    }

    /// Read up to `buf.len()` bytes at `offset`, answering how many.
    pub(crate) fn read<A: VolumeAccess>(
        &self,
        regions: &Regions<A>,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, DriverError> {
        let want = usize::try_from(self.len.saturating_sub(offset))
            .map_or(buf.len(), |left| left.min(buf.len()));
        let buf = &mut buf[..want];
        buf.fill(0);
        let end = offset + want as u64;
        let first = self
            .runs
            .range(..=offset)
            .next_back()
            .map_or(offset, |(&start, _)| start);
        for (&start, run) in self.runs.range(first..end) {
            let run_end = start + run.len;
            if run_end <= offset {
                continue;
            }
            let from = start.max(offset);
            let to = run_end.min(end);
            let span =
                |at: u64| usize::try_from(at - offset).map_err(|_| DriverError::LengthOutOfRange);
            let into = &mut buf[span(from)?..span(to)?];
            let got = regions.read(ARCHIVE_STAGING, run.at + (from - start), into)?;
            if got != into.len() {
                return Err(DriverError::DeviceFault);
            }
        }
        Ok(want)
    }
}

/// Where a member's bytes are.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Data {
    /// In the archive.
    Archived(Archived),
    /// In the staging file.
    Staged(Staged),
}

impl Data {
    /// A file holding nothing.
    pub(crate) fn empty() -> Self {
        Self::Staged(Staged::default())
    }

    /// How many bytes it holds.
    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Archived(archived) => archived.len,
            Self::Staged(staged) => staged.len,
        }
    }
}

/// One value on the heap, placed there fallibly: a decoder's state is tens
/// of kilobytes.
pub(crate) struct Heap<T>(Vec<T>);

impl<T> Heap<T> {
    /// `value`, on the heap.
    pub(crate) fn new(value: T) -> Result<Self, DriverError> {
        let mut slot = Vec::new();
        slot.try_reserve_exact(1)
            .map_err(|_| DriverError::OutOfMemory)?;
        slot.push(value);
        Ok(Self(slot))
    }

    /// The value.
    pub(crate) fn get(&mut self) -> Result<&mut T, DriverError> {
        self.0.first_mut().ok_or(DriverError::DeviceFault)
    }

    /// The value, to read.
    pub(crate) fn get_ref(&self) -> Result<&T, DriverError> {
        self.0.first().ok_or(DriverError::DeviceFault)
    }
}

/// A DEFLATE stream's decoder.
struct Inflate(Heap<tairix_compress::inflate::Inflater>);

impl Inflate {
    fn new() -> Result<Self, DriverError> {
        Heap::new(tairix_compress::inflate::Inflater::new()).map(Self)
    }

    /// A decoder standing where `checkpoint` was taken.
    fn resumed(checkpoint: &Checkpoint) -> Result<Self, DriverError> {
        let mut inflate = Self::new()?;
        inflate.0.get()?.resume(checkpoint);
        Ok(inflate)
    }

    /// Decode into `out`: the bytes produced — none once the stream has
    /// ended — and, where `wants` one, the block start it stood at before
    /// them.
    fn decode<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        input: &mut Input,
        out: &mut [u8],
        wants: bool,
    ) -> Result<(usize, Option<Mark>), DriverError> {
        step::deflate(self.0.get()?, input, regions, out, wants)
    }
}

/// A bzip2 member's decoder, its workspace sized to the stream's level or,
/// for a member shorter than a block, to the member: begun at the stream's
/// header `input` stands at.
fn bunzip_at_head<A: VolumeAccess>(
    regions: &Regions<A>,
    input: &mut Input,
    len: u64,
) -> Result<Bunzip, DriverError> {
    let origin_bit = input
        .position()
        .checked_mul(8)
        .ok_or(DriverError::MediumError)?;
    let level = match *input.fill(regions)? {
        [b'B', b'Z', b'h', digit @ b'1'..=b'9', ..] => digit - b'0',
        _ => return Err(DriverError::MediumError),
    };
    let mut bunzip = Bunzip::at_head(origin_bit, member_work(level, len))?;
    bunzip.begin(regions, input, DriverError::MediumError)?;
    Ok(bunzip)
}

/// The workspace a member of `level` decoding to `len` bytes needs.
fn member_work(level: u8, len: u64) -> usize {
    let symbols = usize::try_from(bzip2::block_symbols(len)).unwrap_or(usize::MAX);
    bzip2::decoder_work(level).min(symbols)
}

/// Decode a member's bzip2 stream into `out`: the bytes produced — none once
/// it has ended — and, where `wants` one, the block it began before them.
fn bunzip<A: VolumeAccess>(
    bunzip: &mut Bunzip,
    regions: &Regions<A>,
    input: &mut Input,
    out: &mut [u8],
    wants: bool,
) -> Result<(usize, Option<Mark>), DriverError> {
    let mut place = None;
    loop {
        match bunzip.step(regions, input, out)? {
            BunzipStep::Decoded(got) => return Ok((got, place)),
            BunzipStep::Began { bit, level } => {
                if wants && place.is_none() {
                    place = Some(Mark::Bzip2 { bit, level });
                }
            }
            BunzipStep::Ended => return Ok((0, place)),
        }
    }
}

/// How a cursor decodes.
enum Decoding {
    Inflate(Inflate),
    Bunzip(Bunzip),
    Arc(Heap<arc::Decoder<Vec<u32>, Vec<u8>>>),
    Implode(Heap<implode::Decoder<Vec<u8>>>),
}

/// One member being decoded in order.
struct Cursor {
    node: u64,
    content_gen: u64,
    /// Bytes decoded so far: where the next read can carry on from.
    produced: u64,
    decoding: Decoding,
    input: Input,
    sum: Sum,
    /// When it was last read, for choosing one to drop.
    used: u64,
}

/// The most members decoded at once: one each for a few readers reading
/// different members in order.
const CURSORS: usize = 4;

/// A place a member's decoding resumes from — a block start, or the
/// member's start where it is `None` — and the member's check taken over
/// every byte before it.
struct MemberPlace {
    decoded: u64,
    sum: Sum,
    from: Option<Mark>,
}

impl Place for MemberPlace {
    fn decoded(&self) -> u64 {
        self.decoded
    }

    fn fresh(&self) -> bool {
        false
    }

    fn held(&self) -> usize {
        self.from.as_ref().map_or(0, Mark::held)
    }
}

/// The places noted of one compressed member.
struct Indexed {
    node: u64,
    content_gen: u64,
    /// Whether its places hold a decoder's window.
    windowed: bool,
    places: Places<MemberPlace>,
    /// When it was last read, for choosing one to drop.
    used: u64,
}

impl Indexed {
    /// The places it holds beyond the member's start.
    fn held(&self) -> usize {
        self.places.len().saturating_sub(1)
    }
}

impl Keeps for Indexed {
    type Place = MemberPlace;

    fn places(&self) -> &Places<MemberPlace> {
        &self.places
    }

    fn places_mut(&mut self) -> &mut Places<MemberPlace> {
        &mut self.places
    }

    fn used(&self) -> u64 {
        self.used
    }
}

/// The most members whose places are kept: each costs a few words beyond
/// its places, and the archive's budget bounds those across them all.
const INDEXED: usize = 16;

/// Bytes skipped through a scratch buffer this long when a read starts past
/// a cursor's place.
const SKIP_LEN: usize = 16 * 1024;

/// A stored member being read in order, its check taken over the bytes as
/// they are read.
struct Verify {
    node: u64,
    content_gen: u64,
    /// Bytes checked so far: where the next read in order starts.
    upto: u64,
    sum: Sum,
    used: u64,
}

/// The members being decoded and the places noted of them, the stored ones
/// being checked, and the archive's one decoded stream, or its RAR reader,
/// where it has one.
pub(crate) struct Cursors {
    slots: Vec<Cursor>,
    indexes: Vec<Indexed>,
    verifying: Vec<Verify>,
    clock: u64,
    stream: Option<crate::stream::Stream>,
    rar: Option<crate::rar::Reader>,
    budget: PlaceBudget,
}

impl Cursors {
    /// No cursor yet, the places noted held to `budget`.
    pub(crate) const fn new(budget: PlaceBudget) -> Self {
        Self {
            slots: Vec::new(),
            indexes: Vec::new(),
            verifying: Vec::new(),
            clock: 0,
            stream: None,
            rar: None,
            budget,
        }
    }

    /// What the places noted are held to.
    pub(crate) const fn budget(&self) -> PlaceBudget {
        self.budget
    }

    /// Give back what the pressure in force no longer leaves derived state:
    /// places first, and every decoder too once it leaves them nothing, each
    /// rebuilt by decoding again when a read needs it.
    pub(crate) fn relieve(&mut self) {
        let ceiling = self.budget.relieve(&mut self.indexes);
        if ceiling == 0 {
            self.slots = Vec::new();
        }
        if let Some(stream) = self.stream.as_mut() {
            stream.relieve();
        }
    }

    /// Forget every cursor and place of `node`.
    pub(crate) fn forget(&mut self, node: u64) {
        self.slots.retain(|cursor| cursor.node != node);
        self.indexes.retain(|indexed| indexed.node != node);
        self.verifying.retain(|verify| verify.node != node);
    }

    /// Forget every cursor and place: the archive they read is gone. A
    /// compressed archive's next stream is read through `stream`.
    pub(crate) fn clear(&mut self, stream: Option<crate::stream::Stream>) {
        self.slots.clear();
        self.indexes.clear();
        self.verifying.clear();
        self.stream = stream;
    }

    /// Read a RAR archive's members through `reader`.
    pub(crate) fn set_rar(&mut self, reader: Option<crate::rar::Reader>) {
        self.rar = reader;
    }

    /// Take the stored bytes `read` at `offset` of `node`'s `archived` bytes
    /// into its check, where they carry on a read from its start: a read
    /// through a member in order is held to its check as it reaches the end,
    /// as a decoded member's is.
    fn verify(
        &mut self,
        (node, content_gen): (u64, u64),
        archived: &Archived,
        offset: u64,
        read: &[u8],
    ) -> Result<(), DriverError> {
        if archived.check == Check::None {
            return Ok(());
        }
        self.clock += 1;
        let found = self.verifying.iter().position(|verify| {
            verify.node == node && verify.content_gen == content_gen && verify.upto == offset
        });
        let at = match found {
            Some(at) => at,
            None if offset == 0 => {
                let fresh = Verify {
                    node,
                    content_gen,
                    upto: 0,
                    sum: Sum::of(archived.check),
                    used: 0,
                };
                if self.verifying.len() < CURSORS {
                    self.verifying
                        .try_reserve(1)
                        .map_err(|_| DriverError::OutOfMemory)?;
                    self.verifying.push(fresh);
                    self.verifying.len() - 1
                } else {
                    let oldest = self
                        .verifying
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, verify)| verify.used)
                        .map_or(0, |(at, _)| at);
                    self.verifying[oldest] = fresh;
                    oldest
                }
            }
            // A read out of order checks nothing.
            None => return Ok(()),
        };
        let verify = &mut self.verifying[at];
        verify.sum.update(read);
        verify.upto += read.len() as u64;
        verify.used = self.clock;
        if verify.upto < archived.len {
            return Ok(());
        }
        let holds = verify.sum.holds(archived.check);
        self.verifying.swap_remove(at);
        if holds {
            Ok(())
        } else {
            Err(DriverError::MediumError)
        }
    }

    /// The archive's decoded stream, where it is one.
    pub(crate) fn stream_mut(&mut self) -> Option<&mut crate::stream::Stream> {
        self.stream.as_mut()
    }

    /// Read up to `buf.len()` bytes at `offset` of `node`'s `archived` bytes,
    /// of content generation `content_gen`, answering how many.
    pub(crate) fn read<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        (node, content_gen): (u64, u64),
        archived: &Archived,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, DriverError> {
        let want = usize::try_from(archived.len.saturating_sub(offset))
            .map_or(buf.len(), |left| left.min(buf.len()));
        if want == 0 {
            return Ok(0);
        }
        let buf = &mut buf[..want];
        if archived.lead != Lead::None {
            return Err(DriverError::DeviceFault);
        }
        match archived.coding {
            Coding::Refused { why, .. } => return Err(why),
            Coding::Stored => {
                let at = archived
                    .at
                    .checked_add(offset)
                    .ok_or(DriverError::MediumError)?;
                if regions.read(ARCHIVE_REGION, at, buf)? != want {
                    return Err(DriverError::MediumError);
                }
                self.verify((node, content_gen), archived, offset, buf)?;
                return Ok(want);
            }
            Coding::Disc { layout, side } => {
                let mut done = 0;
                for (at, len) in on_disc(layout, side, archived.at, offset, want as u64) {
                    let len = usize::try_from(len).map_err(|_| DriverError::MediumError)?;
                    let into = &mut buf[done..done + len];
                    let held = usize::try_from(regions.len().saturating_sub(at))
                        .map_or(len, |held| held.min(len));
                    if regions.read(ARCHIVE_REGION, at, &mut into[..held])? != held {
                        return Err(DriverError::MediumError);
                    }
                    into[held..].fill(0);
                    done += len;
                }
                if done != want {
                    return Err(DriverError::MediumError);
                }
                return Ok(want);
            }
            Coding::Rar { entry } => {
                let reader = self.rar.as_mut().ok_or(DriverError::DeviceFault)?;
                let entry = usize::try_from(entry).map_err(|_| DriverError::DeviceFault)?;
                return reader.read(regions, entry, offset, buf);
            }
            Coding::Stream => {
                let stream = self.stream.as_mut().ok_or(DriverError::DeviceFault)?;
                let at = archived
                    .at
                    .checked_add(offset)
                    .ok_or(DriverError::MediumError)?;
                return if stream.read(regions, at, buf)? == want {
                    Ok(want)
                } else {
                    Err(DriverError::MediumError)
                };
            }
            Coding::Deflate { .. }
            | Coding::Bzip2 { .. }
            | Coding::Arc { .. }
            | Coding::Imploded { .. } => {}
        }
        self.clock += 1;
        let clock = self.clock;
        let indexed = self.indexed((node, content_gen), archived, clock);
        let slot = self.cursor(regions, (node, content_gen), archived, offset, indexed)?;
        self.slots
            .get_mut(slot)
            .ok_or(DriverError::DeviceFault)?
            .used = clock;
        let read = self.decode_at(regions, archived, (slot, indexed), offset, buf);
        if read.is_err() {
            // A decoder that met an error is in no state to carry on.
            self.slots.swap_remove(slot);
        }
        read
    }

    /// Fill `buf` from `offset` of the member the cursor in `slot` decodes,
    /// its places in `indexed`.
    fn decode_at<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        archived: &Archived,
        (slot, indexed): (usize, Option<usize>),
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, DriverError> {
        let mut skip = [0u8; SKIP_LEN];
        loop {
            let produced = self
                .slots
                .get(slot)
                .ok_or(DriverError::DeviceFault)?
                .produced;
            if produced >= offset {
                break;
            }
            let gap = usize::try_from(offset - produced).map_or(SKIP_LEN, |gap| gap.min(SKIP_LEN));
            if self.advance(regions, archived, (slot, indexed), &mut skip[..gap])? == 0 {
                return Err(DriverError::MediumError);
            }
        }
        let mut filled = 0;
        while filled < buf.len() {
            let got = self.advance(regions, archived, (slot, indexed), &mut buf[filled..])?;
            if got == 0 {
                return Err(DriverError::MediumError);
            }
            filled += got;
        }
        Ok(filled)
    }

    /// One step of the cursor in `slot`, noting the place it passes where
    /// its member's places in `indexed` are due one.
    fn advance<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        archived: &Archived,
        (slot, indexed): (usize, Option<usize>),
        out: &mut [u8],
    ) -> Result<usize, DriverError> {
        let cursor = self.slots.get_mut(slot).ok_or(DriverError::DeviceFault)?;
        let wants = indexed
            .and_then(|at| self.indexes.get(at))
            .is_some_and(|indexed| indexed.places.due(cursor.produced))
            && self.budget.keeps_any();
        let (got, place) = cursor.step(regions, archived, out, wants)?;
        if let (Some(place), Some(at)) = (place, indexed) {
            self.budget.note(&mut self.indexes, at, place);
        }
        Ok(got)
    }

    /// Where the places noted of the member `(node, content_gen)` are kept,
    /// made for it where none are, read at `clock`; none for a member whose
    /// coding has no place to resume from but its start.
    fn indexed(
        &mut self,
        (node, content_gen): (u64, u64),
        archived: &Archived,
        clock: u64,
    ) -> Option<usize> {
        let (windowed, span) = match archived.coding {
            Coding::Deflate { .. } => (true, WINDOWED_SPAN),
            Coding::Bzip2 { .. } => (false, 0),
            _ => return None,
        };
        let same = self
            .indexes
            .iter()
            .position(|indexed| indexed.node == node && indexed.content_gen == content_gen);
        // Places noted of another coding resume nothing of this one.
        if let Some(at) = same.filter(|&at| self.indexes[at].windowed == windowed) {
            self.indexes[at].used = clock;
            return Some(at);
        }
        let start = MemberPlace {
            decoded: 0,
            sum: Sum::of(archived.check),
            from: None,
        };
        // An index is an aid, so one there is no room for is not kept.
        let places = Places::new(start, span).ok()?;
        let indexed = Indexed {
            node,
            content_gen,
            windowed,
            places,
            used: clock,
        };
        if let Some(at) = same {
            self.indexes[at] = indexed;
            return Some(at);
        }
        if self.indexes.len() < INDEXED {
            self.indexes.try_reserve(1).ok()?;
            self.indexes.push(indexed);
            return Some(self.indexes.len() - 1);
        }
        // An index holding no place past its member's start costs a rebuild of
        // nothing, so it goes before any that holds one; of those, the oldest.
        let dropped = self
            .indexes
            .iter()
            .enumerate()
            .min_by_key(|(_, indexed)| (indexed.held() > 0, indexed.used))
            .map_or(0, |(at, _)| at);
        self.indexes[dropped] = indexed;
        Some(dropped)
    }

    /// The slot of a cursor of `node` standing at or before `offset` and no
    /// further back than the place nearest before it, in `indexed` where the
    /// member has places; one is resumed from that place where none stands
    /// so.
    fn cursor<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        (node, content_gen): (u64, u64),
        archived: &Archived,
        offset: u64,
        indexed: Option<usize>,
    ) -> Result<usize, DriverError> {
        let place = match indexed {
            Some(at) => Some(
                self.indexes
                    .get(at)
                    .ok_or(DriverError::DeviceFault)?
                    .places
                    .nearest(offset)?,
            ),
            None => None,
        };
        let from = place.map_or(0, |place| place.decoded);
        if let Some((at, _)) = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, cursor)| {
                cursor.node == node
                    && cursor.content_gen == content_gen
                    && (from..=offset).contains(&cursor.produced)
            })
            .max_by_key(|(_, cursor)| cursor.produced)
        {
            return Ok(at);
        }
        let cursor = Cursor::at(regions, (node, content_gen), archived, place)?;
        if self.slots.len() < CURSORS {
            self.slots
                .try_reserve(1)
                .map_err(|_| DriverError::OutOfMemory)?;
            self.slots.push(cursor);
            return Ok(self.slots.len() - 1);
        }
        let oldest = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, cursor)| cursor.used)
            .map_or(0, |(at, _)| at);
        self.slots[oldest] = cursor;
        Ok(oldest)
    }
}

/// A decoder of an ARC-family member coded as `method`, with workspace for
/// its tables where it codes with some.
fn arc_decoding(method: arc::Method) -> Result<Decoding, DriverError> {
    let (table, stack) = arc::decoder_workspace(method);
    let table = tairix_util::fallible::filled(table, 0u32).ok_or(DriverError::OutOfMemory)?;
    let stack = tairix_util::fallible::filled(stack, 0u8).ok_or(DriverError::OutOfMemory)?;
    let decoder = arc::Decoder::new(table, stack, method).map_err(|_| DriverError::BadMagic)?;
    Ok(Decoding::Arc(Heap::new(decoder)?))
}

impl Cursor {
    /// A cursor of the member `(node, content_gen)`, whose bytes `archived`
    /// says, standing at `place`, or at the member's start where there is
    /// none.
    fn at<A: VolumeAccess>(
        regions: &Regions<A>,
        (node, content_gen): (u64, u64),
        archived: &Archived,
        place: Option<&MemberPlace>,
    ) -> Result<Self, DriverError> {
        let from = place.and_then(|place| place.from.as_ref());
        let rest = |packed: u64, at: u64| {
            archived
                .at
                .checked_add(packed)
                .and_then(|end| end.checked_sub(at))
                .ok_or(DriverError::DeviceFault)
        };
        let (decoding, input) = match (archived.coding, from) {
            (Coding::Deflate { packed }, None) => (
                Decoding::Inflate(Inflate::new()?),
                Input::new(archived.at, packed)?,
            ),
            (Coding::Deflate { packed }, Some(Mark::Deflate { at, checkpoint })) => (
                Decoding::Inflate(Inflate::resumed(checkpoint.get_ref()?)?),
                Input::new(*at, rest(packed, *at)?)?,
            ),
            (Coding::Bzip2 { packed }, None) => {
                let mut input = Input::new(archived.at, packed)?;
                let decoding = bunzip_at_head(regions, &mut input, archived.len)?;
                (Decoding::Bunzip(decoding), input)
            }
            (Coding::Bzip2 { packed }, Some(&Mark::Bzip2 { bit, level })) => {
                let at = bit / 8;
                let work = member_work(level, archived.len);
                (
                    Decoding::Bunzip(Bunzip::at_block(level, bit, work)?),
                    Input::new(at, rest(packed, at)?)?,
                )
            }
            (
                Coding::Arc {
                    packed,
                    skip,
                    method,
                },
                None,
            ) => {
                let skip = u64::from(skip);
                let stream = packed.checked_sub(skip).ok_or(DriverError::BadMagic)?;
                let at = archived.at.checked_add(skip).ok_or(DriverError::BadMagic)?;
                (arc_decoding(method)?, Input::new(at, stream)?)
            }
            (Coding::Imploded { packed, flags }, None) => {
                let window = tairix_util::fallible::filled(implode::WINDOW, 0u8)
                    .ok_or(DriverError::OutOfMemory)?;
                let decoder =
                    implode::Decoder::new(window, flags).map_err(|_| DriverError::DeviceFault)?;
                (
                    Decoding::Implode(Heap::new(decoder)?),
                    Input::new(archived.at, packed)?,
                )
            }
            (
                Coding::Deflate { .. }
                | Coding::Bzip2 { .. }
                | Coding::Arc { .. }
                | Coding::Imploded { .. },
                _,
            ) => return Err(DriverError::DeviceFault),
            (
                Coding::Stored
                | Coding::Refused { .. }
                | Coding::Stream
                | Coding::Rar { .. }
                | Coding::Disc { .. },
                _,
            ) => return Err(DriverError::Unsupported),
        };
        Ok(Self {
            node,
            content_gen,
            produced: place.map_or(0, |place| place.decoded),
            decoding,
            input,
            sum: place.map_or(Sum::of(archived.check), |place| place.sum),
            used: 0,
        })
    }

    /// Decode the next bytes into `out`, answering how many — zero only past
    /// the member's end — and, where `wants` one, the place it stood at
    /// before them. The member's check is held to its bytes as the decoder
    /// ends, and the decoder must end exactly where the member does.
    fn step<A: VolumeAccess>(
        &mut self,
        regions: &Regions<A>,
        archived: &Archived,
        out: &mut [u8],
        wants: bool,
    ) -> Result<(usize, Option<MemberPlace>), DriverError> {
        let left = archived.len - self.produced;
        if left == 0 {
            return Ok((0, None));
        }
        let room = usize::try_from(left).map_or(out.len(), |left| left.min(out.len()));
        let (got, from) = match &mut self.decoding {
            Decoding::Inflate(inflate) => {
                inflate.decode(regions, &mut self.input, &mut out[..room], wants)?
            }
            Decoding::Bunzip(decoder) => {
                bunzip(decoder, regions, &mut self.input, &mut out[..room], wants)?
            }
            Decoding::Arc(decoder) => {
                let mut bytes = ByteInput::new(&mut self.input, regions);
                let got = decoder
                    .get()?
                    .read(&mut bytes, &mut out[..room])
                    .map_err(|_| bytes.fault_or(DriverError::MediumError))?;
                (got, None)
            }
            Decoding::Implode(decoder) => {
                let mut bytes = ByteInput::new(&mut self.input, regions);
                let got = decoder
                    .get()?
                    .read(&mut bytes, &mut out[..room])
                    .map_err(|_| bytes.fault_or(DriverError::MediumError))?;
                (got, None)
            }
        };
        if got == 0 {
            return Err(DriverError::MediumError);
        }
        let place = from.map(|from| MemberPlace {
            decoded: self.produced,
            sum: self.sum,
            from: Some(from),
        });
        self.sum.update(&out[..got]);
        self.produced += got as u64;
        if self.produced == archived.len && !self.sum.holds(archived.check) {
            return Err(DriverError::MediumError);
        }
        Ok((got, place))
    }
}

#[cfg(test)]
#[path = "data_tests.rs"]
mod tests;
