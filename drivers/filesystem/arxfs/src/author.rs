//! Filling a volume before anything mounts it: what the image builder
//! (`tools/mkimage`) and the image fixtures lay a volume out with.

use tairix_abi::driver::block::Block;
use tairix_abi::driver::filesystem::{
    FilesystemRead, FilesystemWrite, NodeId, NodeKind, VolumeHost,
};
use tairix_abi::driver::DriverHandle;
use tairix_abi::time::Time64;
use tairix_abi::DriverError;

use crate::{Security, ARXFS, REGISTER_HANDLE_MARKER};

/// The host of a volume being authored: no time passes for it, so no transaction is
/// ever old enough to publish.
struct StillClock;

impl VolumeHost for StillClock {
    fn now_ns(&self) -> Option<u64> {
        Some(0)
    }

    fn wall_time(&self) -> Option<Time64> {
        None
    }

    fn writeback_due(&self, _volume: DriverHandle, _deadline_ns: Option<u64>) {}

    fn reserve_crossed(&self, _volume: DriverHandle, _in_reserve: bool) {}
}

impl<B: Block> ARXFS<B> {
    /// The volume for an author to fill: whatever it plants is published by
    /// [`flush`](FilesystemWrite::flush) alone, as one transaction.
    ///
    /// The metadata of one transaction lies together on the medium, where publishing
    /// every operation leaves each block of it among the copies it superseded. What
    /// is planted is held in memory until it is flushed.
    ///
    /// # Errors
    ///
    /// None in practice: the driver's own handle is a valid one.
    pub fn for_author(self) -> Result<Self, DriverError> {
        let volume = DriverHandle::from_raw(REGISTER_HANDLE_MARKER)?;
        Ok(self.with_volume_host(volume, &StillClock))
    }
}

/// The directory at `components` under `parent`, made together with those above it where
/// they do not exist, each born with the system user's creation default
/// ([`Security::created`]).
///
/// # Errors
///
/// The refusal of the lookup or the creation that failed.
pub fn plant_nested_folder<B: Block>(
    fs: &mut ARXFS<B>,
    parent: NodeId,
    components: &[&[u8]],
) -> Result<NodeId, DriverError> {
    let mut node = parent;
    for dir in components {
        node = match fs.lookup(node, dir) {
            Err(DriverError::NotFound) => fs.create(
                node,
                dir,
                NodeKind::Directory,
                &Security::created(NodeKind::Directory, 0, 0),
            )?,
            found => found?,
        };
    }
    Ok(node)
}

/// Plant a regular file holding `bytes` at `components` (a path of directory names
/// ending in the file name) under `parent`, in the directory
/// [`plant_nested_folder`] answers, born with the system user's creation default.
///
/// The one planting helper of the image builder and the image fixtures, so a test image
/// and a shipped one give the autoload scan an identical on-disk shape. `components` is
/// relative to `parent` (for a signed driver bundle under the `/System` volume's root,
/// `&[b"Drivers", b"bus_mailbox", b"vcmailbox", b"Run"]`).
///
/// # Errors
///
/// Propagates any [`DriverError`] from the underlying create/write, or
/// [`DriverError::Unsupported`] for an empty `components` path. The bytes are
/// stored whole across any short write the write-back bound imposes, so a
/// truncated bundle is never planted.
pub fn plant_nested_file<B: Block>(
    fs: &mut ARXFS<B>,
    parent: NodeId,
    components: &[&[u8]],
    bytes: &[u8],
) -> Result<(), DriverError> {
    let (file_name, dirs) = components.split_last().ok_or(DriverError::Unsupported)?;
    let folder = plant_nested_folder(fs, parent, dirs)?;
    let file = fs.create(
        folder,
        file_name,
        NodeKind::RegularFile,
        &Security::created(NodeKind::RegularFile, 0, 0),
    )?;
    fs.write_all(file, 0, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fmt;

    const RUN: [&[u8]; 4] = [b"Drivers", b"bus_usb", b"hub", b"Run"];

    /// However much is planted, it is the flush that publishes it, in one commit.
    #[test]
    fn what_an_author_plants_is_published_by_the_flush_alone() {
        let mut fs = fmt(512, 4096, 32).for_author().expect("a valid handle");
        let (root, formatted) = (fs.root(), fs.generation);
        for leaf in [b"hub", b"kbd", b"mic"] {
            let path = [RUN[0], RUN[1], leaf, RUN[3]];
            plant_nested_file(&mut fs, root, &path, &[7; 3000]).expect("plants");
        }
        assert_eq!(fs.generation, formatted);
        fs.flush().expect("publishes");
        assert_eq!(fs.generation, formatted + 1);
    }

    /// A folder made ahead of its files is the one they are planted in, and making it
    /// again answers it.
    #[test]
    fn a_file_is_planted_in_the_folder_made_for_it() {
        let mut fs = fmt(512, 4096, 32).for_author().expect("a valid handle");
        let root = fs.root();
        let class = plant_nested_folder(&mut fs, root, &RUN[..2]).expect("made");
        plant_nested_file(&mut fs, root, &RUN, b"signed").expect("plants");
        assert_eq!(plant_nested_folder(&mut fs, root, &RUN[..2]), Ok(class));
        let leaf = fs.lookup(class, RUN[2]).expect("beneath it");
        assert_eq!(plant_nested_folder(&mut fs, root, &RUN[..3]), Ok(leaf));
        assert_eq!(plant_nested_folder(&mut fs, root, &[]), Ok(root));
        assert!(fs.lookup(leaf, RUN[3]).is_ok());
    }

    /// Only a folder that is not there is made: one that cannot be looked up is the
    /// author's to hear of.
    #[test]
    fn a_folder_that_cannot_be_looked_up_is_refused() {
        let mut fs = fmt(512, 4096, 32).for_author().expect("a valid handle");
        let root = fs.root();
        plant_nested_file(&mut fs, root, &[b"Drivers"], b"a file").expect("plants");
        let refused = plant_nested_folder(&mut fs, root, &RUN[..2]);
        assert_eq!(
            refused,
            fs.lookup(root, b"Drivers")
                .and_then(|file| fs.lookup(file, RUN[1]))
        );
        assert!(refused.is_err());
    }
}
