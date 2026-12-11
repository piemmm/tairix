//! The seam through which `mount` reaches the kernel and the network-share
//! service.
//!
//! Listing reuses the [`Transport`](tairix_procinfo::Transport) and
//! [`Output`](tairix_procinfo::Output) seams from `lib/procinfo`; the mounts
//! and the answers for held writes need one of their own, so
//! [`crate::client`] runs against an in-memory fixture with no kernel.

use tairix_abi::imageattach::{ImageAttach, ImageAttachReply};
use tairix_abi::netattach::{NetworkAttach, NetworkAttachReply, OfferId};
use tairix_abi::netshare_ipc::Connect;
use tairix_abi::sysinfo::VOLUME_ID_LEN;
use tairix_abi::volume::VolumeReplayRequest;
use tairix_abi::Errno;
use tairix_netshare::{Error as ShareError, Mounted};
use tairix_procinfo::Caller;

/// Mounts disk images and network shares, and answers for the writes a
/// volume holds.
///
/// The kernel decides what may be mounted and who may answer, for whom, and
/// how, and the network-share service what it serves; this seam only carries
/// each request there and its answer back. As a [`Caller`] it says who runs
/// the tool and where a path it names leads: a mount's target, and the volume
/// an answer names.
pub trait Mounter: Caller {
    /// The primary group the command runs as, as the kernel attests it — the
    /// group the kernel presents a private share to — or `None` when it will
    /// not say.
    fn group(&self) -> Option<u32>;

    /// Whether the command holds the mount authority, as the kernel attests
    /// it: what a share presented to others needs.
    fn may_mount(&self) -> bool;

    /// Mount the volume the disk image `image` holds as `attach` asks, the
    /// image opened read-write unless `attach` is read-only or the caller may
    /// only read it.
    ///
    /// # Errors
    ///
    /// The refusal to open `image`, or the kernel's to mount it: e.g.
    /// [`Errno::Busy`] while it is locked against the attach — any lock
    /// refuses a writable one — [`Errno::ReadOnly`] for `-w` of an image that
    /// will not write, [`Errno::LimitExceeded`] past the images a user may
    /// have mounted.
    fn attach(&self, image: &str, attach: &ImageAttach<'_>) -> Result<ImageAttachReply, Errno>;

    /// Carry `request` to the kernel: the writes the volume it names holds
    /// written to its medium, or given up.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: e.g. [`Errno::PermissionDenied`] for a caller
    /// whose authority does not reach the volume, [`Errno::Stale`] for one no
    /// longer awaiting an answer, [`Errno::ReadOnly`] for writes kept because
    /// the medium no longer proves itself unmutated.
    fn replay(&self, request: VolumeReplayRequest) -> Result<(), Errno>;

    /// Have the network-share service serve `share` on `connect`'s endpoint,
    /// read-only when `read_only` is set, and offer its volume to the caller.
    ///
    /// # Errors
    ///
    /// The service's refusal, or why it could not be asked.
    fn serve(
        &self,
        connect: Connect<'_>,
        share: &str,
        read_only: bool,
    ) -> Result<Mounted, ShareError>;

    /// Withdraw the offer `offer`, which the caller was made and did not
    /// attach.
    ///
    /// # Errors
    ///
    /// As [`Self::serve`].
    fn withdraw(&self, offer: OfferId) -> Result<(), ShareError>;

    /// Attach the network volume offered as `offer`, as `attach` asks.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: e.g. [`Errno::PermissionDenied`] for a
    /// presentation the caller may not ask for.
    fn attach_share(
        &self,
        offer: OfferId,
        attach: &NetworkAttach<'_>,
    ) -> Result<NetworkAttachReply, Errno>;

    /// Take down the volume published as `volume_id`, which the caller
    /// attached.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: e.g. [`Errno::Busy`] while a file on it is open.
    fn detach(&self, volume_id: [u8; VOLUME_ID_LEN]) -> Result<(), Errno>;
}
