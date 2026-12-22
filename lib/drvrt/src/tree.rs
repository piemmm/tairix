//! A device channel's publication to the hardware tree, behind a
//! host-testable seam over the two calls it makes.

use tairix_abi::hwtree::{HwResource, HW_NODE_ROOT};
use tairix_abi::{Errno, HwDeviceClass, HwMatchKey, HwNode};

/// The hardware-tree calls a channel's publication makes.
pub(crate) trait TreeCalls {
    /// Mirrors [`tairix_rt::hw_emit_node`].
    fn emit(&mut self, node: &HwNode) -> i64;
    /// Mirrors [`tairix_rt::hw_node_settle`].
    fn settle(&mut self) -> i64;
}

/// A channel's node: what the device is, the bound endpoint the node names,
/// and the facts it states.
#[derive(Copy, Clone, Debug)]
pub struct ChannelNode<'a> {
    /// The device's class.
    pub class: HwDeviceClass,
    /// The channel's `compatible`.
    pub compatible: &'a [u8],
    /// The bound endpoint the channel is served on.
    pub endpoint: u64,
    /// What the node states beside the endpoint.
    pub facts: &'a [HwResource],
}

/// Publish through `tree` the nodes of `channels`, in order, then settle the
/// driver's own node: they are every child a channel-serving driver's device
/// presents, so the device manager, which waits for the settle, never sees a
/// device with only some of its channels.
///
/// # Errors
///
/// Why a node could not be built or was refused, settling nothing.
pub(crate) fn publish_channels(
    tree: &mut impl TreeCalls,
    channels: &[ChannelNode<'_>],
) -> Result<(), Errno> {
    for channel in channels {
        let mut node = HwNode::new(0, HW_NODE_ROOT, channel.class);
        node.push_match_key(HwMatchKey::compatible(channel.compatible)?)?;
        node.push_resource(HwResource::endpoint(channel.endpoint))?;
        for fact in channel.facts {
            node.push_resource(*fact)?;
        }
        Errno::syscall_result(tree.emit(&node))?;
    }
    // A refused settle only leaves the device manager to wait out its bound.
    let _ = tree.settle();
    Ok(())
}
