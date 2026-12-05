//! A picture file drawn as its own content (`plans/FILES-INTERACTION.md`
//! FI12).
//!
//! A thumbnail is the request's own tier, so it falls to the file's class
//! picture whenever it will not serve. The file is streamed to the injected
//! rasteriser rather than read whole here, and the rasteriser decodes it in the
//! parser sandbox, fitted to the slot, so neither the read nor the decode costs
//! more than the file and the slot.

use alloc::string::String;

use tairix_abi::fs::DocumentStamp;
use tairix_fsmeta::preset::acorn;
use tairix_raster::Surface;

use crate::artwork::{ArtworkRasteriser, ArtworkReader};
use crate::picture::Artwork;

/// Largest picture file a thumbnail is drawn from, in bytes.
///
/// A fixed bound on untrusted input, not a capacity: a thumbnail is decoration
/// produced for every picture on screen, so a file past it draws its class
/// picture rather than costing a read and an upload of its whole length.
pub const MAX_THUMBNAIL_BYTES: u64 = 32 << 20;

/// The file a thumbnail pictures, as its listing described it; its format is
/// the one its bytes' signature names.
///
/// Keyed by the version of the file its listing named as well as its path, so
/// a changed or replaced file is decoded afresh rather than served the picture
/// another held.
#[derive(Clone, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Thumbnail {
    /// The file's absolute path.
    pub path: String,
    /// The version of the file the listing named.
    pub stamp: DocumentStamp,
}

/// A file opened to stream a thumbnail from.
pub trait ArtworkDocument {
    /// What the open handle reported of the file when it was opened.
    fn stamp(&self) -> DocumentStamp;

    /// What the open handle reports of the file now, or `None` when it cannot
    /// say — which a caller asking whether a read saw one version takes as no.
    fn restamp(&mut self) -> Option<DocumentStamp> {
        None
    }

    /// Fill `into` from the file at `offset`, answering how many bytes were
    /// read, or `None` when the read fails.
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Option<usize>;
}

/// The picture of `thumbnail` at `side` pixels, framed at the bounds the
/// rasteriser fitted it to, or `None` when the file is gone, past
/// [`MAX_THUMBNAIL_BYTES`], no longer what its listing described, or refused
/// by the rasteriser.
pub(crate) fn render_thumbnail<R, D>(
    reader: &mut R,
    rasteriser: &mut D,
    thumbnail: &Thumbnail,
    side: u32,
) -> Option<Artwork>
where
    R: ArtworkReader + ?Sized,
    D: ArtworkRasteriser + ?Sized,
{
    // A listing that named no file names nothing an open could be checked
    // against.
    if side == 0 || thumbnail.stamp.id.is_none() || thumbnail.stamp.size > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let mut document = reader.open(&thumbnail.path)?;
    // A file changed or replaced since it was listed is not the picture this
    // key names; its next listing asks under its new stamp.
    if document.stamp() != thumbnail.stamp {
        return None;
    }
    let fitted = rasteriser.thumbnail(side, &mut *document)?;
    let expected = (side as usize)
        .checked_mul(side as usize)
        .and_then(|area| area.checked_mul(4))?;
    if fitted.pixels.len() != expected {
        return None;
    }
    Artwork::framed(
        Surface::from_rgba8(side, side, &fitted.pixels)?,
        fitted.bounds,
    )
}

/// The production [`ArtworkDocument`]: a regular file opened for reading
/// under the caller's own identity, read at an offset.
///
/// One implementation for every surface that draws thumbnails, so the open and
/// the positional read are not re-derived beside each.
#[cfg(feature = "rt")]
pub struct RtDocument {
    file: tairix_rt::File,
    stamp: DocumentStamp,
}

/// The most entries of a folder read to find a name in it: a containment
/// bound on a hostile folder, far past the few dozen an application holds.
const LISTING_MOST: usize = 4096;

/// The file `inside` names within `dir`, as RISC OS names it: each component
/// walked from `dir` through no symbolic link, so what is reached lies inside
/// `dir`, and found spelt as it is, else as `HostFS` finds a RISC OS name on a
/// volume keeping no RISC OS metadata ([`acorn::host_name_index`]). `None`
/// where a component is missing, a link, ambiguous, refused, or one no walk
/// beneath `dir` takes: empty, `.` or `..`.
pub fn walk_inside<D: tairix_fscopy::tree::Dir>(dir: D, inside: &str) -> Option<D::File> {
    if inside
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return None;
    }
    let mut at = dir;
    let mut components = inside.split('/');
    let leaf = components.next_back()?;
    for component in components {
        let name = riscos_entry(&at, component)?;
        at = at.open_dir(&name).ok()?;
    }
    let name = riscos_entry(&at, leaf)?;
    at.open_file(&name, false).ok()
}

/// The entry of `dir` RISC OS's `name` names: `name` itself where `dir`
/// holds it, else the one entry listed as it.
fn riscos_entry<D: tairix_fscopy::tree::Dir>(dir: &D, name: &str) -> Option<String> {
    match dir.open_node(name) {
        Ok(_) => return tairix_util::fallible::concatenated(&[name]),
        Err(tairix_abi::Errno::NotFound) => {}
        Err(_) => return None,
    }
    let leaf = acorn::leaf_to_riscos(name.as_bytes()).ok()?;
    let mut entries = dir.entries(LISTING_MOST).ok()?;
    let at = acorn::host_name_index(
        entries.iter().map(|entry| entry.name.as_str()),
        leaf.as_bytes(),
    )
    .ok()??;
    Some(entries.swap_remove(at).name)
}

#[cfg(feature = "rt")]
impl RtDocument {
    /// Open the file at `path`, or `None` when it is missing, unreadable, not
    /// a regular file, or a symbolic link: a name swapped for a link after it
    /// was listed is never followed.
    #[must_use]
    pub fn open(path: &str) -> Option<Self> {
        let flags = tairix_abi::fs::OpenFlags::READ.union(tairix_abi::fs::OpenFlags::NO_FOLLOW);
        Self::regular(tairix_rt::File::open(path.as_bytes(), flags).ok()?)
    }

    /// Open the file `inside` names within the directory `dir`, as
    /// [`walk_inside`] finds it; `None` as [`open`](Self::open) refuses, or
    /// where a component is a link.
    #[must_use]
    pub fn open_inside(dir: &str, inside: &str) -> Option<Self> {
        let dir = tairix_rt::Dir::open(dir.as_bytes()).ok()?;
        Self::regular(walk_inside(dir, inside)?)
    }

    /// `file`, where it is a regular file.
    fn regular(file: tairix_rt::File) -> Option<Self> {
        let stat = file.stat().ok()?;
        (stat.kind == tairix_abi::fs::FileKind::Regular).then_some(Self {
            file,
            stamp: DocumentStamp::of(&stat),
        })
    }
}

#[cfg(feature = "rt")]
impl ArtworkDocument for RtDocument {
    fn stamp(&self) -> DocumentStamp {
        self.stamp
    }

    fn restamp(&mut self) -> Option<DocumentStamp> {
        self.file.stat().ok().map(|stat| DocumentStamp::of(&stat))
    }

    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Option<usize> {
        self.file.read_at(offset, into).ok()
    }
}

/// The production [`StoreFile`](crate::store::StoreFile): the blob the
/// app-data service delegated, read and written at an offset.
#[cfg(feature = "rt")]
impl crate::store::StoreFile for tairix_rt::File {
    fn read_exact_at(&mut self, offset: u64, into: &mut [u8]) -> bool {
        let mut done = 0;
        while done < into.len() {
            let Some(at) = offset.checked_add(done as u64) else {
                return false;
            };
            match tairix_rt::File::read_at(self, at, &mut into[done..]) {
                Ok(0) | Err(_) => return false,
                Ok(read) => done += read,
            }
        }
        true
    }

    fn write_all_at(&mut self, offset: u64, from: &[u8]) -> bool {
        let mut done = 0;
        while done < from.len() {
            let Some(at) = offset.checked_add(done as u64) else {
                return false;
            };
            match tairix_rt::File::write_at(self, at, &from[done..]) {
                Ok(0) | Err(_) => return false,
                Ok(written) => done += written,
            }
        }
        true
    }

    fn set_len(&mut self, len: u64) -> bool {
        self.truncate(len).is_ok()
    }

    fn byte_len(&mut self) -> Option<u64> {
        tairix_rt::File::stat(self).ok().map(|stat| stat.size)
    }
}

#[cfg(test)]
#[path = "thumbnail_tests.rs"]
mod tests;
