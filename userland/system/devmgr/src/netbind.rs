//! Handing a discovered NIC device channel to the network stack.
//!
//! A NIC driver process, once the device manager has autoloaded it for a
//! matched network node, brings its device online and publishes a child
//! *device-channel* hardware-tree node: `compatible = "tairix,netchan"`,
//! carrying the reserved call-endpoint id it bound as an
//! [`HwResourceKind::Endpoint`](tairix_abi::hwtree::HwResourceKind::Endpoint)
//! grant request. Emitting that node bumps the
//! hardware-tree generation, waking the device manager's reactive loop.
//!
//! This module is the pure policy for that reaction: recognise each device's
//! `netchan` node, read its endpoint, and — for each channel not already
//! handed over — ask the network stack to bind it (over the [`NetstackBind`]
//! seam, so the loop stays host-testable). The stack becomes the channel's
//! client, sizes the shared frame region, attaches, and manages the
//! interface; the device manager only names *which* endpoint and *what to
//! call* a new interface.
//!
//! A device's channels are read only once its driver has settled its node: a
//! driver publishes every channel its device serves before it settles, so a
//! radio — a device serving a `wlanchan` beside its `netchan` — is never seen
//! with only its frames and named as a wired NIC. A radio's interface is
//! `wlanN`, any other `netN`, and the name belongs to the device for as long
//! as it is present, a stack that restarted included.
//!
//! Each channel is handed over once, by the node it was published as
//! (tracked in [`NetBindState`]). A driver that restarts publishes its channel
//! again as a new node under the same device, while the ended instance's may
//! linger in the tree, so a device's live channel is its newest: a new one is
//! handed over under the interface's name, and the stack moves the interface
//! onto it. A device that leaves takes its channels with it, and the stack is
//! told to let the channel go. A hand-off that fails (the stack is not up yet,
//! or refuses) is fail-soft — logged and retried at the next reaction, exactly
//! like an unavailable driver store — never fatal to the observe loop.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::driver::net_channel::NETCHAN_NODE_COMPATIBLE;
use tairix_abi::driver::wlan_channel::WLANCHAN_NODE_COMPATIBLE;
use tairix_abi::net_ipc::{
    validate_if_name, BoundDriver, NetBondConfigMsg, NetInterfaceConfigMsg, NetworkSettings,
    IF_NAME_LEN,
};
use tairix_abi::{Errno, HwNode};
use tairix_log::{EventId, Field, FieldValue, Level, Sink};

use crate::events;
use crate::handoff::{self, Ledger};

/// The device manager's call into the network stack to bind one NIC
/// driver's device channel to a new managed interface.
///
/// The production implementation (the freestanding `devmgr` `Run` binary)
/// backs this with an `ipc_call` to the reserved
/// [`NETSTACK_ENDPOINT`](tairix_abi::net_ipc::NETSTACK_ENDPOINT) carrying a
/// [`NetstackRequest::BindDriver`](tairix_abi::net_ipc::NetstackRequest::BindDriver);
/// the kernel gates the call on the device manager's `CAP_NET_ADMIN`, so the
/// seam adds no authority. It is abstracted here so the reactive loop is
/// host-testable against a recording double.
pub trait NetstackBind {
    /// Ask the network stack to bind the NIC driver's device-channel
    /// `endpoint_id` as the managed interface `iface`, recording the NIC's
    /// stable hardware location `node_location` (the register-window base of
    /// the device manager's matched hardware-tree node, or `0` when none was
    /// resolvable) so a `network.conf` `<iface>.match.node` binding can name
    /// this physical device by where it sits on the bus.
    ///
    /// `channel` is the node the driver published the channel as, which
    /// tells one driver instance's channel from the next.
    ///
    /// Answers what the stack bound: the device's MAC, which is how a
    /// `network.conf` `<iface>.match.mac` selector names it, and the
    /// interface serving it, which a returning device keeps whatever it was
    /// offered.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal, or a transport failure — treated
    /// fail-soft by the caller (retried when the tree next moves or a volume
    /// is mounted).
    fn bind_driver(
        &mut self,
        endpoint_id: u64,
        iface: &[u8; IF_NAME_LEN],
        node_location: u64,
        channel: u32,
    ) -> Result<BoundDriver, Errno>;

    /// Tell the network stack the channel published as `channel` is served
    /// no more: its device left the tree, or its driver ended.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal — [`Errno::NotFound`] for a channel it
    /// already let go — or a transport failure.
    fn unbind_driver(&mut self, channel: u32) -> Result<(), Errno>;

    /// Deliver the stack-wide `net.*` policy to the network stack
    /// (`plans/NETWORK.md` N9b-2).
    ///
    /// The production implementation backs this with an `ipc_call` to the
    /// [`NETSTACK_ENDPOINT`](tairix_abi::net_ipc::NETSTACK_ENDPOINT)
    /// carrying a
    /// [`NetstackRequest::ApplyNetworkSettings`](tairix_abi::net_ipc::NetstackRequest::ApplyNetworkSettings);
    /// the kernel gates it on `CAP_NET_ADMIN`, so the seam adds no
    /// authority.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal, or a transport failure — treated
    /// fail-soft by the caller (retried when the tree next moves or a volume
    /// is mounted).
    fn apply_settings(&mut self, settings: NetworkSettings) -> Result<(), Errno>;

    /// Deliver one managed interface's declarative configuration to the
    /// network stack (`plans/NETWORK.md` N9b-3-1).
    ///
    /// The production implementation backs this with an `ipc_call` to the
    /// [`NETSTACK_ENDPOINT`](tairix_abi::net_ipc::NETSTACK_ENDPOINT)
    /// carrying the framed [`NetInterfaceConfigMsg`]; the kernel gates it on
    /// `CAP_NET_ADMIN`, so the seam adds no authority.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal or a transport failure.
    fn apply_interface_config(&mut self, config: &NetInterfaceConfigMsg) -> Result<(), Errno>;

    /// Compose (or reconfigure) a bond interface in the network stack
    /// (`plans/NETWORK.md` §6.3).
    ///
    /// The production implementation backs this with an `ipc_call` to the
    /// [`NETSTACK_ENDPOINT`](tairix_abi::net_ipc::NETSTACK_ENDPOINT)
    /// carrying the framed [`NetBondConfigMsg`]; the kernel gates it on
    /// `CAP_NET_ADMIN`, so the seam adds no authority.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal or a transport failure.
    fn apply_bond_config(&mut self, config: &NetBondConfigMsg) -> Result<(), Errno>;
}

/// The device manager's memory of which NIC channels it has handed to the
/// network stack, by the node each was published as; the name each present
/// device's interface has; and the next index of each kind of name.
///
/// Only a *successful* hand-off consumes an interface index (a refused one is
/// retried under the same name next time).
#[derive(Default)]
pub struct NetBindState {
    bound: Ledger<u32, BoundNic>,
    names: BTreeMap<u32, [u8; IF_NAME_LEN]>,
    next_wired: u32,
    next_radio: u32,
}

/// A NIC channel handed to the network stack, as a `network.conf` selector
/// names it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BoundNic {
    /// The device's own address, as the stack read it from the driver.
    pub mac: [u8; 6],
    /// The NIC's hardware location, `0` when none was resolvable.
    pub node_location: u64,
    /// The device node the channel was published under.
    pub device: u32,
    /// The name the channel was handed over under.
    pub alias: [u8; IF_NAME_LEN],
}

impl NetBindState {
    /// A fresh state with nothing bound.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the channel published as the node `channel` has been handed
    /// over.
    #[must_use]
    pub fn is_bound(&self, channel: u32) -> bool {
        self.bound.get(channel).is_some()
    }

    /// Forget every hand-off, so each live channel is offered again under
    /// its device's name.
    pub fn reoffer(&mut self) {
        self.bound.reoffer();
    }

    /// Every NIC handed over.
    pub fn nics(&self) -> impl Iterator<Item = &BoundNic> {
        self.bound.records()
    }

    /// Whether the last pass left a discovered channel unbound.
    #[must_use]
    pub fn has_deferred_work(&self) -> bool {
        self.bound.has_deferred_work()
    }
}

/// The stable hardware location of the NIC `device` in `nodes`: the lowest
/// register-window base of the device node a `netchan` was emitted under (the
/// driver's matched node), or `0` when it is absent or exposes no register
/// window.
///
/// The register-window base is the device's fixed position on the bus (an
/// MMIO aperture base, a PCI BAR base), so it is a discovery-order-
/// independent identity a `network.conf` `<iface>.match.node` key can name.
/// The *lowest* window is chosen so a multi-window PCI function yields one
/// deterministic value regardless of the order its windows were emitted.
#[must_use]
fn device_register_base(device: u32, nodes: &[HwNode]) -> u64 {
    nodes
        .iter()
        .find(|candidate| candidate.id() == device)
        .and_then(|device| {
            device
                .resources()
                .iter()
                .filter_map(tairix_abi::HwResource::register_window_base)
                .min()
        })
        .unwrap_or(0)
}

/// A channel a device published: the node it was published as and the
/// endpoint it names.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Channel {
    /// The node.
    pub node: u32,
    /// The endpoint it is served on.
    pub endpoint: u64,
}

/// The newest channel of each kind a device published.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceChannels {
    /// Its frames, over `netchan-v1`.
    pub frames: Option<Channel>,
    /// A radio's control, over `wlanchan-v1`.
    pub control: Option<Channel>,
}

/// The ids of the settled nodes of `nodes`, ascending.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the list cannot be allocated.
pub fn settled_ids(nodes: &[HwNode]) -> Result<Vec<u32>, Errno> {
    let mut settled = Vec::new();
    settled
        .try_reserve_exact(nodes.iter().filter(|node| node.is_settled()).count())
        .map_err(|_| Errno::OutOfMemory)?;
    settled.extend(
        nodes
            .iter()
            .filter(|node| node.is_settled())
            .map(HwNode::id),
    );
    settled.sort_unstable();
    Ok(settled)
}

/// The live channels of each device in `nodes` whose driver has settled,
/// `settled` being [`settled_ids`] of them, keyed by the device.
#[must_use]
pub fn live_channels(nodes: &[HwNode], settled: &[u32]) -> BTreeMap<u32, DeviceChannels> {
    let mut live: BTreeMap<u32, DeviceChannels> = BTreeMap::new();
    for node in nodes
        .iter()
        .filter(|node| settled.binary_search(&node.parent()).is_ok())
    {
        let (frames, endpoint) =
            if let Some(endpoint) = node.channel_endpoint(NETCHAN_NODE_COMPATIBLE) {
                (true, endpoint)
            } else if let Some(endpoint) = node.channel_endpoint(WLANCHAN_NODE_COMPATIBLE) {
                (false, endpoint)
            } else {
                continue;
            };
        let channels = live.entry(node.parent()).or_default();
        let held = if frames {
            &mut channels.frames
        } else {
            &mut channels.control
        };
        if held.is_none_or(|newest| node.id() > newest.node) {
            *held = Some(Channel {
                node: node.id(),
                endpoint,
            });
        }
    }
    live
}

/// Bring the network stack's channels in step with `nodes` through
/// `netstack`, recording each hand-off in `state`: let go each channel no
/// longer its device's live one, and hand over each device's live channel not
/// yet handed over — under the name its device's interface has, else a new
/// one. A device keeps its name while its node stays in the tree, its driver
/// restarting included.
///
/// A refusal is fail-soft: logged and recorded on the state as deferred work,
/// never fatal to the observe loop. The caller retries it under a bounded
/// deadline — the stack binding its endpoint bumps no generation, so a caller
/// waiting only for one would leave the NIC unattached for the life of the
/// boot.
pub fn bind_channels(
    nodes: &[HwNode],
    live: &BTreeMap<u32, DeviceChannels>,
    state: &mut NetBindState,
    netstack: &mut dyn NetstackBind,
    sink: &dyn Sink,
) {
    state.bound.begin();
    release_departed(nodes, live, state, netstack, sink);
    hand_over_new(nodes, live, state, netstack, sink);
}

/// Let go each channel `state` handed over that is no longer its device's
/// live one in `live` — its device left, or its driver ended or restarted —
/// before any successor is handed over: the stack never displaces a channel
/// it still serves. A device's name is forgotten only once its node leaves
/// `nodes`.
fn release_departed(
    nodes: &[HwNode],
    live: &BTreeMap<u32, DeviceChannels>,
    state: &mut NetBindState,
    netstack: &mut dyn NetstackBind,
    sink: &dyn Sink,
) {
    let frames_of = |device: u32| live.get(&device).and_then(|channels| channels.frames);
    let NetBindState { bound, names, .. } = state;
    bound.release(
        |node, nic| frames_of(nic.device).map(|channel| channel.node) != Some(node),
        |node, _| netstack.unbind_driver(node),
        |_, nic| {
            if !nodes.iter().any(|present| present.id() == nic.device) {
                names.remove(&nic.device);
            }
            audit(
                sink,
                events::NETSTACK_UNBOUND,
                Level::Info,
                "netchan device left the tree; its channel let go",
                &nic.alias,
                nic.node_location,
                None,
            );
        },
        |_, nic, err| {
            audit(
                sink,
                events::NETSTACK_BIND_FAILED,
                Level::Warn,
                "netchan device-channel release failed; will retry",
                &nic.alias,
                nic.node_location,
                Some(err),
            );
        },
    );
}

/// Hand `netstack` each device's live channel in `live` not yet handed over,
/// under the name its superseded channel had, else a new one.
fn hand_over_new(
    nodes: &[HwNode],
    live: &BTreeMap<u32, DeviceChannels>,
    state: &mut NetBindState,
    netstack: &mut dyn NetstackBind,
    sink: &dyn Sink,
) {
    for (&device, channels) in live {
        let Some(channel) = channels.frames else {
            continue;
        };
        if state.bound.get(channel.node).is_some() {
            continue;
        }
        let radio = channels.control.is_some();
        let named = state.names.get(&device).copied();
        let alias = named.unwrap_or_else(|| {
            if radio {
                iface_name(RADIO_PREFIX, state.next_radio)
            } else {
                iface_name(WIRED_PREFIX, state.next_wired)
            }
        });
        // The derived name is always valid; refuse to bind one that is not
        // rather than hand the stack a name it would reject (fail closed).
        if validate_if_name(&alias).is_err() {
            continue;
        }
        // The NIC's stable hardware location: the register-window base of
        // the device node this `netchan` was emitted under (the driver's
        // matched node). The stack records it so a `match.node`
        // configuration can bind an admin alias to this physical device.
        let node_location = device_register_base(device, nodes);
        let handed = state.bound.hand_over(channel.node, || {
            netstack
                .bind_driver(channel.endpoint, &alias, node_location, channel.node)
                .map(|bound| BoundNic {
                    mac: bound.mac,
                    node_location,
                    device,
                    alias: bound.iface,
                })
        });
        match handed {
            Ok(BoundNic { alias, .. }) => {
                state.names.insert(device, alias);
                if named.is_none() {
                    let next = if radio {
                        &mut state.next_radio
                    } else {
                        &mut state.next_wired
                    };
                    *next = next.saturating_add(1);
                }
                audit(
                    sink,
                    events::NETSTACK_BOUND,
                    Level::Info,
                    "netchan device channel bound to network stack",
                    &alias,
                    node_location,
                    None,
                );
            }
            Err(err) => {
                audit(
                    sink,
                    events::NETSTACK_BIND_FAILED,
                    Level::Warn,
                    "netchan device-channel bind to network stack failed; will retry",
                    &alias,
                    node_location,
                    Some(err),
                );
            }
        }
    }
}

/// A `netchan` node carrying `endpoint`, for this crate's tests.
///
/// Shared so the observe loop's tests drive the same node shape
/// [`bind_channels`] matches, rather than a second hand-built copy.
#[cfg(test)]
pub(crate) fn netchan_node(id: u32, endpoint: u64) -> HwNode {
    use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HwResource, HW_NODE_ROOT};

    let mut node = HwNode::new(id, HW_NODE_ROOT, HwDeviceClass::Network);
    node.push_match_key(HwMatchKey::compatible(NETCHAN_NODE_COMPATIBLE).expect("key"))
        .expect("push key");
    node.push_resource(HwResource::endpoint(endpoint))
        .expect("push resource");
    node
}

/// The name of a wired interface's kind.
const WIRED_PREFIX: &[u8] = b"net";

/// The name of a radio's interface's kind.
const RADIO_PREFIX: &[u8] = b"wlan";

/// The `n`th interface name of the kind `prefix` (`net0`, `wlan1`, …):
/// lowercase ASCII, NUL-padded, valid per [`validate_if_name`].
fn iface_name(prefix: &[u8], n: u32) -> [u8; IF_NAME_LEN] {
    let mut name = [0u8; IF_NAME_LEN];
    name[..prefix.len()].copy_from_slice(prefix);
    let digits = tairix_digits::decimal::significant(u64::from(n));
    let end = prefix.len() + digits;
    tairix_digits::decimal::fill(&mut name[prefix.len()..end], u64::from(n));
    name
}

/// Emit one audit record carrying the interface alias and the NIC's stable
/// bus location.
///
/// The `node` field is the register-window base of the driver's matched
/// hardware-tree node — the value a `network.conf` `<iface>.match.node`
/// selector names. Recording it beside the alias lets an operator (and the
/// live-boot verticals) correlate an admin alias to the physical device it
/// was bound to; `0` means no location was resolvable.
fn audit(
    sink: &dyn Sink,
    id: EventId,
    level: Level,
    message: &'static str,
    iface: &[u8; IF_NAME_LEN],
    node_location: u64,
    error: Option<Errno>,
) {
    let named = Field {
        key: "iface",
        value: FieldValue::Str(tairix_abi::net_ipc::if_name_str(iface)),
    };
    let place = Field {
        key: "node",
        value: FieldValue::UnsignedInt(node_location),
    };
    handoff::audit(sink, id, level, message, named, Some(place), error);
}

#[cfg(test)]
mod tests {
    extern crate alloc;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    use super::*;
    use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HwResource, HW_NODE_ROOT};
    use tairix_log::Event;

    /// A recording [`NetstackBind`] double: captures each bind and unbind
    /// and answers each bind with a scripted result.
    struct RecordingBind {
        calls: RefCell<Vec<(u64, [u8; IF_NAME_LEN], u64)>>,
        channels: RefCell<Vec<u32>>,
        unbinds: RefCell<Vec<u32>>,
        results: RefCell<Vec<Result<BoundDriver, Errno>>>,
    }

    impl RecordingBind {
        fn new(results: Vec<Result<BoundDriver, Errno>>) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                channels: RefCell::new(Vec::new()),
                unbinds: RefCell::new(Vec::new()),
                results: RefCell::new(results),
            }
        }
    }

    impl NetstackBind for RecordingBind {
        fn bind_driver(
            &mut self,
            endpoint_id: u64,
            iface: &[u8; IF_NAME_LEN],
            node_location: u64,
            channel: u32,
        ) -> Result<BoundDriver, Errno> {
            self.calls
                .borrow_mut()
                .push((endpoint_id, *iface, node_location));
            self.channels.borrow_mut().push(channel);
            self.results.borrow_mut().pop().unwrap_or(Ok(BoundDriver {
                mac: MAC,
                iface: *iface,
            }))
        }

        fn unbind_driver(&mut self, channel: u32) -> Result<(), Errno> {
            self.unbinds.borrow_mut().push(channel);
            Ok(())
        }

        fn apply_settings(&mut self, _settings: NetworkSettings) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_interface_config(&mut self, _config: &NetInterfaceConfigMsg) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_bond_config(&mut self, _config: &NetBondConfigMsg) -> Result<(), Errno> {
            Ok(())
        }
    }

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];

    /// What the stack answers for an interface named `iface`.
    fn bound_as(iface: &str) -> BoundDriver {
        BoundDriver {
            mac: MAC,
            iface: name(iface),
        }
    }

    struct NullSink;
    impl Sink for NullSink {
        fn write_event(&self, _event: &Event<'_>) {}
    }

    fn name(text: &str) -> [u8; IF_NAME_LEN] {
        let mut out = [0u8; IF_NAME_LEN];
        out[..text.len()].copy_from_slice(text.as_bytes());
        out
    }

    #[test]
    fn iface_names_count_up_and_are_valid() {
        assert_eq!(iface_name(WIRED_PREFIX, 0), name("net0"));
        assert_eq!(iface_name(WIRED_PREFIX, 9), name("net9"));
        assert_eq!(iface_name(RADIO_PREFIX, 15), name("wlan15"));
        assert_eq!(iface_name(WIRED_PREFIX, u32::MAX), name("net4294967295"));
        assert_eq!(iface_name(RADIO_PREFIX, u32::MAX), name("wlan4294967295"));
        for prefix in [WIRED_PREFIX, RADIO_PREFIX] {
            for n in (0..16).chain([u32::MAX]) {
                validate_if_name(&iface_name(prefix, n)).expect("derived name is valid");
            }
        }
    }

    /// The device node `id`, its driver settled.
    fn device(id: u32) -> HwNode {
        let mut node = HwNode::new(id, HW_NODE_ROOT, HwDeviceClass::Network);
        node.set_settled(true);
        node
    }

    /// The channel `id`, carrying `endpoint`, of the device node `device`.
    fn channel_of(device: u32, id: u32, endpoint: u64) -> HwNode {
        let mut node = netchan_node(id, endpoint);
        node.set_identity(id, device);
        node
    }

    /// The radio control channel `id`, carrying `endpoint`, of `device`.
    fn control_of(device: u32, id: u32, endpoint: u64) -> HwNode {
        use tairix_abi::hwtree::{HwMatchKey, HwResource};
        let mut node = HwNode::new(id, device, HwDeviceClass::Network);
        node.push_match_key(HwMatchKey::compatible(WLANCHAN_NODE_COMPATIBLE).expect("key"))
            .expect("push key");
        node.push_resource(HwResource::endpoint(endpoint))
            .expect("push resource");
        node
    }

    fn bind(nodes: &[HwNode], state: &mut NetBindState, netstack: &mut RecordingBind) {
        let settled = settled_ids(nodes).expect("ids");
        bind_channels(
            nodes,
            &live_channels(nodes, &settled),
            state,
            netstack,
            &NullSink,
        );
    }

    #[test]
    fn each_channel_is_bound_once_and_named_in_order() {
        let nodes = alloc::vec![
            device(20),
            device(30),
            channel_of(20, 2, 100),
            channel_of(30, 3, 200)
        ];
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        bind(&nodes, &mut state, &mut netstack);
        // First pass binds both, names net0/net1. The device nodes expose no
        // register window, so each reports no hardware location (`0`).
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![(100, name("net0"), 0), (200, name("net1"), 0)]
        );
        // A second pass over the same (persistent) nodes binds nothing.
        bind(&nodes, &mut state, &mut netstack);
        assert_eq!(netstack.calls.borrow().len(), 2, "no channel re-bound");
        assert!(state.is_bound(2) && state.is_bound(3));
    }

    #[test]
    fn a_refused_bind_is_retried_and_does_not_consume_a_name() {
        let nodes = alloc::vec![device(20), channel_of(20, 2, 100)];
        let mut state = NetBindState::new();
        // First call refused, second (retry) accepted.
        let mut netstack =
            RecordingBind::new(alloc::vec![Ok(bound_as("net0")), Err(Errno::NotConnected)]);
        bind(&nodes, &mut state, &mut netstack);
        assert!(!state.is_bound(2), "a refused bind is not recorded");
        assert!(state.has_deferred_work());
        bind(&nodes, &mut state, &mut netstack);
        assert!(state.is_bound(2), "retried and bound");
        // Both attempts used net0 — a refusal never consumed the index.
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![(100, name("net0"), 0), (100, name("net0"), 0)]
        );
    }

    /// A driver publishes all its channels before it settles, so a device
    /// still coming up is left alone: a radio caught between its two
    /// channels would otherwise be named as a wired NIC.
    #[test]
    fn a_device_whose_driver_has_not_settled_is_left_until_it_has() {
        let mut coming_up = device(20);
        coming_up.set_settled(false);
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        bind(
            &[coming_up, channel_of(20, 2, 100)],
            &mut state,
            &mut netstack,
        );
        assert!(netstack.calls.borrow().is_empty());
        assert!(
            !state.has_deferred_work(),
            "the settle moves the tree, so nothing is retried on a timer"
        );
        let settled = [device(20), channel_of(20, 2, 100), control_of(20, 3, 300)];
        bind(&settled, &mut state, &mut netstack);
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![(100, name("wlan0"), 0)]
        );
    }

    #[test]
    fn radios_and_wired_nics_are_counted_apart() {
        let nodes = [
            device(20),
            device(30),
            device(40),
            channel_of(20, 2, 100),
            channel_of(30, 3, 200),
            control_of(30, 4, 201),
            channel_of(40, 5, 300),
        ];
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        bind(&nodes, &mut state, &mut netstack);
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![
                (100, name("net0"), 0),
                (200, name("wlan0"), 0),
                (300, name("net1"), 0)
            ]
        );
    }

    /// Regression: hand-offs were keyed by endpoint, which a restarted driver
    /// binds again, so its new channel was taken for the one already handed
    /// over and the stack kept a channel to an ended instance.
    #[test]
    fn a_restarted_drivers_channel_is_handed_over_under_the_same_name() {
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        bind(
            &[device(20), channel_of(20, 2, 100)],
            &mut state,
            &mut netstack,
        );
        // The ended instance's node lingers beside its successor's.
        let restarted = [device(20), channel_of(20, 2, 100), channel_of(20, 9, 100)];
        bind(&restarted, &mut state, &mut netstack);
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![(100, name("net0"), 0), (100, name("net0"), 0)]
        );
        assert_eq!(*netstack.channels.borrow(), alloc::vec![2, 9]);
        assert_eq!(
            *netstack.unbinds.borrow(),
            alloc::vec![2],
            "the ended instance's channel is let go before its successor's is handed over"
        );
        assert!(state.is_bound(9) && !state.is_bound(2));
        // A device that arrives later still takes the next name.
        bind(
            &[
                device(20),
                device(30),
                channel_of(20, 9, 100),
                channel_of(30, 10, 200),
            ],
            &mut state,
            &mut netstack,
        );
        assert_eq!(netstack.calls.borrow()[2], (200, name("net1"), 0));
    }

    /// Regression: a device whose driver was restarting fell out of the live
    /// channels while unsettled and lost its name, coming back under another
    /// while the stack kept its interface under the first.
    #[test]
    fn a_device_keeps_its_name_while_its_driver_restarts() {
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        let radio = [device(20), channel_of(20, 2, 100), control_of(20, 3, 101)];
        bind(&radio, &mut state, &mut netstack);
        let mut restarting = device(20);
        restarting.set_settled(false);
        bind(&[restarting], &mut state, &mut netstack);
        assert_eq!(*netstack.unbinds.borrow(), alloc::vec![2]);
        assert_eq!(state.nics().count(), 0);
        let back = [device(20), channel_of(20, 8, 100), control_of(20, 9, 101)];
        bind(&back, &mut state, &mut netstack);
        assert_eq!(
            netstack.calls.borrow().last().map(|call| call.1),
            Some(name("wlan0")),
            "the same name, as the stack still has it"
        );
    }

    /// The stack's answer is the name a device's interface has: a returning
    /// device keeps its own whatever it was offered.
    #[test]
    fn the_name_the_stack_answers_is_the_one_recorded() {
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(alloc::vec![Ok(bound_as("lan"))]);
        bind(
            &[device(20), channel_of(20, 2, 100)],
            &mut state,
            &mut netstack,
        );
        assert_eq!(state.nics().next().map(|nic| nic.alias), Some(name("lan")));
        state.reoffer();
        bind(
            &[device(20), channel_of(20, 2, 100)],
            &mut state,
            &mut netstack,
        );
        assert_eq!(
            netstack.calls.borrow().last().map(|call| call.1),
            Some(name("lan")),
            "and the one offered again"
        );
    }

    #[test]
    fn a_device_that_leaves_has_its_channel_let_go() {
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        let both = [
            device(20),
            device(30),
            channel_of(20, 2, 100),
            channel_of(30, 3, 200),
        ];
        bind(&both, &mut state, &mut netstack);
        bind(
            &[device(20), channel_of(20, 2, 100)],
            &mut state,
            &mut netstack,
        );
        assert_eq!(*netstack.unbinds.borrow(), alloc::vec![3]);
        assert!(!state.is_bound(3) && state.is_bound(2));
        assert_eq!(state.nics().count(), 1);
    }

    /// Regression: a re-offer forgot which name each device had, so a stack
    /// that restarted was handed every interface under a new one.
    #[test]
    fn a_reoffer_hands_every_live_channel_over_again_under_its_name() {
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        let both = [
            device(20),
            device(30),
            channel_of(20, 2, 100),
            channel_of(30, 3, 200),
            control_of(30, 4, 201),
        ];
        bind(&both, &mut state, &mut netstack);
        state.reoffer();
        bind(&both, &mut state, &mut netstack);
        assert_eq!(*netstack.channels.borrow(), alloc::vec![2, 3, 2, 3]);
        assert_eq!(
            netstack
                .calls
                .borrow()
                .iter()
                .map(|call| call.1)
                .collect::<Vec<_>>(),
            [name("net0"), name("wlan0"), name("net0"), name("wlan0")]
        );
        assert!(netstack.unbinds.borrow().is_empty());
        assert!(state.is_bound(2) && state.is_bound(3));
    }

    #[test]
    fn a_netchan_reports_its_parent_device_register_base_as_the_location() {
        // A discovered NIC device node with an MMIO register window at
        // 0x0a00_0000, and the `netchan` its driver emitted as a child.
        let mut device = device(7);
        device
            .push_match_key(HwMatchKey::virtio(1))
            .expect("push key");
        device
            .push_resource(HwResource::mmio(0x0a00_0000, 0x200))
            .expect("push mmio");
        let nodes = alloc::vec![device, channel_of(7, 8, 100)];
        let mut state = NetBindState::new();
        let mut netstack = RecordingBind::new(Vec::new());
        bind(&nodes, &mut state, &mut netstack);
        // The interface is bound carrying the parent's register-window base
        // as its stable hardware location.
        assert_eq!(
            *netstack.calls.borrow(),
            alloc::vec![(100, name("net0"), 0x0a00_0000)]
        );
    }
}
