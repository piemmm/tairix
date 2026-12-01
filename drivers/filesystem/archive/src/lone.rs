//! A lone compressed file (`plans/ARCHIVES.md` AR5, AR13): a gzip or bzip2
//! stream that holds no tar, or a RISC OS Squash file, served as a volume of
//! its one file. The file is named by the gzip header's name, else by the
//! archive's own name less its ending, as gzip and bzip2 name what they
//! decompress and as a Squash file's `,fca` types it. A Squash file's header
//! gives its file's RISC OS load and execution words, so its type and date.
//! Its bytes may be written, a gzip one's name changed and a Squash one's
//! words, the stream then compressed again whole.

use alloc::vec::Vec;

use tairix_abi::driver::filesystem::{NameMatching, NodeKind, NodeTimes, StampField};
use tairix_abi::time::{Time64, NANOS_PER_SEC_U64};
use tairix_abi::volume::{ArchiveName, FormatName};
use tairix_abi::DriverError;
use tairix_compress::squash::{self, FileHeader as SquashHeader};
use tairix_fsmeta::preset::acorn::{self, Filetype};
use tairix_fsserve::VolumeAccess;

use crate::data::{Archived, Check, Coding, Data, Lead};
use crate::format::{Content, Format, Placed, Read};
use crate::name::{servable, Charset};
use crate::region::Regions;
use crate::riscos::{self, Words, UNRECORDED_ATTR};
use crate::stream::{Compression, Packing, Stream, Writer};
use crate::tree::{Body, Meta, Recorded, Tree, ROOT};
use crate::zip::directory_meta;

/// The endings gzip gives what it compresses, each with what it stands in
/// place of.
const GZIP_ENDINGS: &[(&[u8], &[u8])] = &[
    (b".gz", b""),
    (b".z", b""),
    (b"-gz", b""),
    (b"-z", b""),
    (b"_z", b""),
    (b".tgz", b".tar"),
    (b".taz", b".tar"),
];

/// The endings bzip2 gives what it compresses, each with what it stands in
/// place of.
const BZIP2_ENDINGS: &[(&[u8], &[u8])] = &[
    (b".bz2", b""),
    (b".bz", b""),
    (b".tbz2", b".tar"),
    (b".tbz", b".tar"),
];

/// The ending that types a Squash file where its volume keeps no type: `,`
/// and its file type.
const SQUASH_ENDING: [u8; 4] = {
    let [first, second, third] = Filetype::from_low_bits(squash::FILE_TYPE).hex();
    [b',', first, second, third]
};

/// The ending a Squash file's name carries, which its file's name lacks.
const SQUASH_ENDINGS: &[(&[u8], &[u8])] = &[(&SQUASH_ENDING, b"")];

/// What bzip2 appends to a name that carries none of its endings.
const NO_ENDING: &[u8] = b".out";

/// The name the file has when nothing names it: an archive attached by no
/// name, which only a test does.
const UNNAMED: &[u8] = b"data";

/// What a lone file's archive keeps: how its stream is written, and the name
/// its file takes from the archive's, which a gzip header then need not
/// record.
pub(crate) struct Lone {
    packing: Packing,
    derived: Vec<u8>,
}

impl Lone {
    /// What the mount table calls the archive.
    pub(crate) const fn format_name(&self) -> FormatName {
        match self.packing.compression() {
            Compression::Gzip => FormatName::Gzip,
            Compression::Bzip2 => FormatName::Bzip2,
            Compression::Squash => FormatName::Squash,
        }
    }

    /// What the stream keeps of the modification time of its file, which has
    /// `meta`: a gzip header's unsigned seconds, the zero meaning none,
    /// nothing of bzip2's, and a Squash file's typed words' RISC OS stamp.
    pub(crate) fn modified_field(&self, meta: &Meta) -> Option<StampField> {
        match self.packing {
            Packing::Gzip { .. } => Some(StampField::new(
                Time64::UNIX_EPOCH,
                NANOS_PER_SEC_U64,
                1..1 << 32,
            )),
            Packing::Bzip2 { .. } => None,
            Packing::Squash(_) => riscos::stamp_field(meta),
        }
    }

    /// Refuse a name the stream cannot record: any for bzip2 and Squash,
    /// whose streams record none, and for gzip one with a character ISO
    /// 8859-1 lacks.
    pub(crate) fn admits_name(&self, name: &[u8]) -> Result<(), DriverError> {
        match self.packing {
            Packing::Gzip { .. } if Charset::Latin1.encode(name).is_some() => Ok(()),
            Packing::Gzip { .. } => Err(DriverError::LengthOutOfRange),
            Packing::Bzip2 { .. } | Packing::Squash(_) => Err(DriverError::Unsupported),
        }
    }

    /// Whether the file's RISC OS fields are kept: a Squash file's words.
    pub(crate) const fn keeps_attributes(&self) -> bool {
        matches!(self.packing, Packing::Squash(_))
    }

    /// Refuse RISC OS fields `object` the stream cannot keep: a Squash file
    /// records no attributes, so its file keeps those it is read with.
    pub(crate) fn keeps_object(&self, object: &acorn::Object) -> Result<(), DriverError> {
        match self.packing {
            Packing::Squash(_) if object.attr != UNRECORDED_ATTR => Err(DriverError::OutOfRange),
            _ => Ok(()),
        }
    }

    /// The longest file the stream can record: a Squash file's header keeps
    /// its length in a word.
    pub(crate) const fn largest_member(&self) -> u64 {
        match self.packing {
            Packing::Squash(_) => u32::MAX as u64,
            Packing::Gzip { .. } | Packing::Bzip2 { .. } => u64::MAX,
        }
    }

    /// How the stream is written from `tree`: a gzip header naming the file
    /// where the archive's own name does not, stamped with its modification
    /// time; a Squash file's header with its length and its words.
    pub(crate) fn packing(&self, tree: &Tree) -> Result<Packing, DriverError> {
        let (_, node) = the_file(tree)?;
        Ok(match &self.packing {
            Packing::Gzip { name: recorded, .. } => {
                let name = if recorded.is_none() && node.name == self.derived {
                    None
                } else {
                    Some(
                        Charset::Latin1
                            .encode(&node.name)
                            .ok_or(DriverError::LengthOutOfRange)?,
                    )
                };
                // A time a header's word cannot hold is recorded as none.
                let mtime = u32::try_from(node.meta.times.modified.secs()).unwrap_or(0);
                Packing::Gzip { name, mtime }
            }
            bzip2 @ Packing::Bzip2 { .. } => bzip2.clone(),
            Packing::Squash(_) => {
                let Body::File(data) = &node.body else {
                    return Err(DriverError::DeviceFault);
                };
                let words = riscos::words_of(&node.meta, Filetype::DATA)?;
                Packing::Squash(SquashHeader {
                    length: u32::try_from(data.len()).map_err(|_| DriverError::LengthOutOfRange)?,
                    load: words.load,
                    exec: words.exec,
                })
            }
        })
    }
}

/// Write the one file `tree` holds onto the next archive's stream.
pub(crate) fn write<A: VolumeAccess>(
    tree: &Tree,
    content: &mut Content<'_, A>,
    out: &mut Writer<'_, '_, A>,
) -> Result<Vec<Placed>, DriverError> {
    let (id, node) = the_file(tree)?;
    let Body::File(data) = &node.body else {
        return Err(DriverError::DeviceFault);
    };
    content.copy_into((id, node.content_gen), data, out)?;
    let mut placed = Vec::new();
    placed
        .try_reserve_exact(1)
        .map_err(|_| DriverError::OutOfMemory)?;
    placed.push(Placed {
        id,
        data: Some(stream_data(data.len())),
        kept: None,
        notes: None,
    });
    Ok(placed)
}

/// The one file `tree` holds.
fn the_file(tree: &Tree) -> Result<(u64, &crate::tree::Node), DriverError> {
    let mut named = tree.nodes().filter(|&(id, node)| id != ROOT && node.named);
    match (named.next(), named.next()) {
        (Some((id, node)), None) if matches!(node.body, Body::File(_)) => Ok((id, node)),
        _ => Err(DriverError::DeviceFault),
    }
}

/// A file's `len` bytes, the whole of the decoded stream.
const fn stream_data(len: u64) -> Data {
    Data::Archived(Archived {
        at: 0,
        lead: Lead::None,
        len,
        coding: Coding::Stream,
        check: Check::None,
    })
}

/// Read the lone file the stream `regions` holds is, written as `packing`
/// says, of an archive attached by `archive`.
///
/// # Errors
///
/// The stream's refusal; [`DriverError::OutOfMemory`].
pub(crate) fn read<A: VolumeAccess>(
    regions: &Regions<A>,
    packing: Packing,
    mut stream: Stream,
    archive: Option<&ArchiveName>,
) -> Result<Read, DriverError> {
    let len = match &packing {
        Packing::Squash(header) => stream.measure_within(regions, u64::from(header.length))?,
        Packing::Gzip { .. } | Packing::Bzip2 { .. } => stream.measure(regions)?,
    };
    let derived = match archive {
        Some(archive) => decompressed_name(packing.compression(), archive.as_bytes())?,
        None => joined(UNNAMED, b"")?,
    };
    let (name, mtime) = match &packing {
        Packing::Gzip { name, mtime } => (name.as_deref().and_then(recorded_name), *mtime),
        Packing::Bzip2 { .. } | Packing::Squash(_) => (None, 0),
    };
    let meta = match &packing {
        // A stream that decodes to other than its header's length is not
        // the file the header describes.
        Packing::Squash(header) if len != u64::from(header.length) => {
            return Err(DriverError::MediumError);
        }
        Packing::Squash(header) => riscos::meta_of(
            Some(Words {
                load: header.load,
                exec: header.exec,
                attr: acorn::attr_to_fileswitch(UNRECORDED_ATTR),
            }),
            None,
            NodeKind::RegularFile,
        ),
        Packing::Gzip { .. } | Packing::Bzip2 { .. } => Meta {
            mode: 0o644,
            owner: None,
            times: NodeTimes {
                created: Time64::UNIX_EPOCH,
                modified: if mtime == 0 {
                    Time64::UNIX_EPOCH
                } else {
                    Time64::from_secs(i64::from(mtime))
                },
                accessed: Time64::UNIX_EPOCH,
                changed: Time64::UNIX_EPOCH,
            },
            acorn: None,
            recorded: Recorded::default(),
        },
    };
    let mut tree = Tree::new(NameMatching::Exact, directory_meta());
    let name = match name {
        Some(name) => name,
        None => joined(&derived, b"")?,
    };
    tree.add(ROOT, &name, Body::File(stream_data(len)), meta, None)?;
    Ok(Read {
        tree,
        format: Format::Lone(Lone { packing, derived }),
        refusal: None,
        stream: Some(stream),
        rar: None,
    })
}

/// The name a gzip header records, as a served name: its last component,
/// as gzip itself takes it, read as ISO 8859-1, or `None` for one that
/// names nothing.
fn recorded_name(field: &[u8]) -> Option<Vec<u8>> {
    let leaf = field.rsplit(|&byte| byte == b'/').next()?;
    let name = Charset::Latin1.decode(leaf)?;
    servable(&name).then_some(name)
}

/// The name of what an archive named `archive` decompresses to: the name
/// with its compressor's ending replaced, else, for gzip and bzip2, with
/// [`NO_ENDING`] added, else the name itself — a Squash file's file is
/// named as the Squash file is.
fn decompressed_name(compression: Compression, archive: &[u8]) -> Result<Vec<u8>, DriverError> {
    let endings = match compression {
        Compression::Gzip => GZIP_ENDINGS,
        Compression::Bzip2 => BZIP2_ENDINGS,
        Compression::Squash => SQUASH_ENDINGS,
    };
    for &(ending, stands_for) in endings {
        if let Some(stem) = strip_ending(archive, ending) {
            let name = joined(stem, stands_for)?;
            if servable(&name) {
                return Ok(name);
            }
        }
    }
    if compression != Compression::Squash {
        let name = joined(archive, NO_ENDING)?;
        if servable(&name) {
            return Ok(name);
        }
    }
    joined(archive, b"")
}

/// Whether an archive named `name` is a tar by its ending, compressed or
/// not.
pub(crate) fn names_tar(name: &[u8]) -> bool {
    [GZIP_ENDINGS, BZIP2_ENDINGS]
        .iter()
        .flat_map(|endings| endings.iter())
        .any(|&(ending, stands_for)| match strip_ending(name, ending) {
            Some(stem) => stands_for == b".tar" || strip_ending(stem, b".tar").is_some(),
            None => false,
        })
}

/// `name` less `ending`, matched without regard to ASCII case, where it ends
/// so and holds more.
fn strip_ending<'n>(name: &'n [u8], ending: &[u8]) -> Option<&'n [u8]> {
    let cut = name
        .len()
        .checked_sub(ending.len())
        .filter(|&cut| cut > 0)?;
    name[cut..]
        .eq_ignore_ascii_case(ending)
        .then(|| &name[..cut])
}

/// `head` then `tail`, owned.
fn joined(head: &[u8], tail: &[u8]) -> Result<Vec<u8>, DriverError> {
    let mut out = Vec::new();
    out.try_reserve_exact(head.len() + tail.len())
        .map_err(|_| DriverError::OutOfMemory)?;
    out.extend_from_slice(head);
    out.extend_from_slice(tail);
    Ok(out)
}

#[cfg(test)]
#[path = "lone_tests.rs"]
mod tests;
