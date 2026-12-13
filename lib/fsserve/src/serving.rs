//! The loop a served volume's driver runs: the kernel's calls answered and
//! the open transaction published on its commit timer, one source a turn, so
//! no stream of calls holds back the timer or a change of pressure band.

use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::Errno;

use crate::{Clock, ServedFilesystem, ServedHost, Server, Window};

/// The serving endpoint's token in the loop's wait set.
pub(crate) const ENDPOINT_TOKEN: u64 = 0;
/// The memory-pressure wake's token in the loop's wait set.
pub(crate) const PRESSURE_TOKEN: u64 = 1;

/// What the loop takes from the kernel.
pub(crate) trait Kernel {
    /// The monotonic clock the commit deadline is reported on.
    fn now(&self) -> u64;
    /// The token of the source ready next in turn, waiting as long as
    /// `timeout` for one: `None` once it passes.
    fn wait(&mut self, timeout: u64) -> Result<Option<u64>, Errno>;
    /// One call queued on the endpoint, read into `request`: its ticket and
    /// length.
    fn receive(&mut self, request: &mut [u8]) -> Result<Option<(u64, usize)>, Errno>;
    /// Answer the call `ticket`.
    fn reply(&mut self, ticket: u64, reply: &[u8]);
    /// Whether the pressure band moved since it was last read.
    fn pressure_moved(&mut self) -> bool;
}

/// Why the loop ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Ended {
    /// The wait set faulted.
    WaitFaulted,
    /// The kernel withdrew the volume, and its endpoint with it.
    Removed,
    /// A call could not be received.
    ReceiveFailed,
}

/// Answer the kernel's calls on `kernel` through `window` and publish on the
/// commit timer `reports` keeps, until the loop ends.
pub(crate) fn serve<F: ServedFilesystem, C: Clock, W: Window + ?Sized>(
    server: &mut Server<'_, F, C>,
    reports: &ServedHost<C>,
    kernel: &mut impl Kernel,
    window: &mut W,
    request: &mut [u8],
    reply: &mut [u8],
) -> Ended {
    loop {
        let now = kernel.now();
        if reports.take_due(now) {
            // A publish that fails leaves its transaction for the next
            // operation, exactly as an in-kernel volume's does.
            let _ = server.publish();
            continue;
        }
        let timeout = reports
            .due()
            .map_or(NO_TIMEOUT_NS, |at| at.saturating_sub(now));
        match kernel.wait(timeout) {
            Ok(Some(ENDPOINT_TOKEN)) => match kernel.receive(request) {
                Ok(Some((ticket, len))) => {
                    let len = server.answer(request.get(..len).unwrap_or(&[]), window, reply);
                    kernel.reply(ticket, reply.get(..len).unwrap_or(&[]));
                }
                Ok(None) => {}
                Err(Errno::NotFound) => return Ended::Removed,
                Err(_) => return Ended::ReceiveFailed,
            },
            Ok(Some(PRESSURE_TOKEN)) if kernel.pressure_moved() => server.relieve(),
            Ok(_) => {}
            Err(_) => return Ended::WaitFaulted,
        }
    }
}

#[cfg(test)]
#[path = "serving_tests.rs"]
mod tests;
