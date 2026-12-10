//! The seams `smbtree` reaches the discovery service and the network-share
//! service through, so [`crate::client`] runs against in-memory fixtures.

use tairix_abi::discovery_ipc::Entry;
use tairix_abi::netshare_ipc::{Connect, Shares};
use tairix_discovery::walk::Directory;
use tairix_discovery::{DiscoveryError, Waited};
use tairix_netshare::Error as ShareError;

pub use tairix_util::output::Output;

/// A discovery session the catalogue of storage browses in.
pub trait Browser: Directory {
    /// Park until the service rings the session or the monotonic instant
    /// `until` passes, handing each entry taken to `each`.
    ///
    /// # Errors
    ///
    /// The service's refusal, or a wait that failed.
    fn wait(
        &mut self,
        until: u64,
        each: &mut dyn FnMut(&Entry<'_>),
    ) -> Result<Waited, DiscoveryError>;

    /// The monotonic clock, in nanoseconds.
    fn now(&self) -> u64;
}

/// The network-share service a host's shares are listed through.
pub trait Lister {
    /// The disk shares `connect`'s endpoint offers, the special ones too
    /// when `special` is set, borrowed until the next call.
    ///
    /// # Errors
    ///
    /// The service's refusal, or why it could not be asked.
    fn shares(&mut self, connect: Connect<'_>, special: bool) -> Result<Shares<'_>, ShareError>;
}
