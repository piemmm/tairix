//! The production transport: the wireless service's endpoint, called through
//! the kernel, and the counts its notice carries. Compiled only for a
//! freestanding program that opts into the `program` feature.

use tairix_abi::notice::{Notice, NoticeTopic, WirelessMoves};
use tairix_abi::wlan::{WLAN_ANSWER_WITHIN_NS, WLAN_ENDPOINT};
use tairix_abi::Errno;

use crate::Transport;

/// The wireless service's endpoint, called directly and given up on past
/// [`WLAN_ANSWER_WITHIN_NS`].
pub struct RtTransport;

impl Transport for RtTransport {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        tairix_rt::call_within(WLAN_ENDPOINT, request, reply, WLAN_ANSWER_WITHIN_NS)
    }
}

/// The counts the wireless service last published, or `None` where none can
/// be read: a desk handed none reads everything again.
#[must_use]
pub fn published_moves() -> Option<WirelessMoves> {
    match tairix_rt::notice(NoticeTopic::Wireless) {
        Ok(Notice::Wireless(moves)) => Some(moves),
        _ => None,
    }
}
