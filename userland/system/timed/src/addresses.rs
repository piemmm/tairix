//! Where the servers in use are, looked up afresh for each request.

use alloc::vec::Vec;

use tairix_abi::Errno;
use tairix_net::addr::IpAddr;
use tairix_resolver::TargetFailure;
use tairix_timesync::TimeServer;

/// Why a request that was due never left the machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unsent {
    /// The server's name led to no address.
    Unresolved(TargetFailure),
    /// The network stack refused the socket or the packet.
    Refused(Errno),
}

impl From<Errno> for Unsent {
    fn from(refusal: Errno) -> Self {
        Self::Refused(refusal)
    }
}

/// The servers in use, addressed as the engine addresses them: by position.
///
/// A name is looked up for every request rather than once: a pool answers
/// each lookup with different members and drops the ones that stop serving,
/// so an address kept for the boot would outlive its server. The last answer
/// is kept only for while no resolver answers.
pub struct ServerAddresses {
    servers: Vec<Known>,
}

struct Known {
    server: TimeServer,
    last: Option<IpAddr>,
}

impl ServerAddresses {
    /// The `servers` selected, none of them looked up yet.
    #[must_use]
    pub fn new(servers: &[TimeServer]) -> Self {
        Self {
            servers: servers
                .iter()
                .map(|server| Known {
                    server: server.clone(),
                    last: None,
                })
                .collect(),
        }
    }

    /// The address of the server at `index`, asking `look_up` for one the
    /// network did not supply as an address.
    ///
    /// # Errors
    ///
    /// [`Unsent::Unresolved`] with the lookup's own reason.
    pub fn address(
        &mut self,
        index: u8,
        look_up: &mut dyn FnMut(&str) -> Result<IpAddr, TargetFailure>,
    ) -> Result<IpAddr, Unsent> {
        let known = self
            .servers
            .get_mut(usize::from(index))
            .ok_or(Unsent::Refused(Errno::OutOfRange))?;
        if let Some(address) = known.server.address {
            return Ok(address);
        }
        match look_up(&known.server.name) {
            Ok(address) => {
                known.last = Some(address);
                Ok(address)
            }
            Err(TargetFailure::Unanswered) => known
                .last
                .ok_or(Unsent::Unresolved(TargetFailure::Unanswered)),
            Err(failure) => Err(Unsent::Unresolved(failure)),
        }
    }
}

#[cfg(test)]
#[path = "addresses_tests.rs"]
mod tests;
