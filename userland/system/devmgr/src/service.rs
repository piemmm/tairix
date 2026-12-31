//! The device manager's reactive match-and-load loop.
//!
//! The `Run` service fetches the kernel-decoded driver catalogue (the
//! read-only `/System` store is static for the life of the system), then reads the discovered hardware tree, loads a
//! driver for every node that matches a catalogue bundle, and **blocks**
//! until the tree changes and re-reads it — the reactive discovery the
//! hotplug model requires. Both halves are pure with respect to the kernel:
//! the loop reads/waits through the [`HwTreeService`] seam and fetches/loads
//! through the [`DriverStoreCall`] seam, so its logic — fetch once, then
//! unload and match-and-load whenever a generation advance changes the node
//! set or what its suppliers serve — is exercised on the host against
//! scripted doubles, independently
//! of the freestanding
//! `hw_tree_read` / `hw_tree_wait` / `ipc_call` syscalls it binds in
//! production.
//!
//! The loop never busy-spins: [`HwTreeService::wait_for_change`] parks until
//! the store's generation advances, indefinitely once nothing is
//! outstanding. The exceptions are the milestones with no generation bump
//! behind them — an unfetched catalogue, and a device channel a service was
//! not yet up to accept — which wait under a bounded retry deadline
//! (`DEFERRED_RETRY_NS`) that doubles while they keep failing, up to
//! `DEFERRED_RETRY_MAX_NS`, and resets on any move. A failure in a tree-seam
//! operation ends the loop fail-closed with the reported [`Errno`]; a catalogue that cannot be fetched is fail-soft —
//! the service loads nothing but keeps observing.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::iter;

use tairix_abi::hwtree::snapshot_nodes;
use tairix_abi::hwtree::HW_TREE_READ_START;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::sound_cue::SoundEvent;
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{Errno, HwNode, HwTreeHeader, NoticeTopic};
use tairix_devmatch::DriverCandidate;
use tairix_log::{log as log_event, Event, Level, Sink};
use tairix_util::fallible::read_snapshot;

use crate::audiobind::{self, AudioBaselineSource, AudioBindState, AudiodBind};
use crate::autoload::{match_and_load, unload_vanished, AutoloadState, NodeReport};
use crate::events;
use crate::netbind::{
    bind_channels, live_channels, settled_ids, DeviceChannels, NetBindState, NetstackBind,
};
use crate::netcfg::{
    deliver_interface_configs, deliver_network_settings, NetConfigState, NetIfConfigState,
    NetworkConfigSource, NetworkInterfaceConfigSource,
};
use crate::presence::{BootSettle, Devices, Pending, Presence};
use crate::store::{fetch_catalogue, Catalogue, CatalogueDriver, DriverStoreCall};
use crate::wlanbind::{bind_radios, WlanBindState, WlandBind};

/// The kernel-facing hardware-tree operations the reactive loop performs,
/// abstracted so the loop is host-testable against a scripted double.
///
/// The production implementation (the freestanding `devmgr` `Run` binary)
/// backs these with the `hw_tree_read` / `hw_tree_wait` `abi-v1` syscalls
/// and writes node reports to its inherited diagnostic stream (fd 2).
pub trait HwTreeService {
    /// Read the current hardware-tree snapshot into `buf`, returning the
    /// number of bytes written (a [`HwTreeHeader`] followed by its node
    /// records). Fails closed with the reported [`Errno`] — an undersized
    /// buffer is [`Errno::BufferTooSmall`], never a truncated read.
    fn read_tree(&mut self, buf: &mut [u8]) -> Result<usize, Errno>;

    /// Block until the hardware tree moves (reactive re-match and hotplug)
    /// or the mount table does — the root volume being mounted is when the
    /// administrator's configuration becomes readable — or until
    /// `timeout_ns` elapses; `u64::MAX` waits indefinitely. Returns which
    /// moved, [`Errno::TimedOut`] if the deadline elapsed with neither
    /// moving, or fails closed with the reported [`Errno`].
    fn wait_for_change(&mut self, timeout_ns: u64) -> Result<Woken, Errno>;

    /// Whether the tree has moved since it was last read, so far as is known without
    /// waiting. Any other move met on the way is the next
    /// [`wait_for_change`](Self::wait_for_change)'s to answer.
    fn has_moved(&mut self) -> bool;

    /// Report the decoded snapshot header (its generation and node count)
    /// after a read.
    fn on_header(&mut self, header: &HwTreeHeader);

    /// Report one decoded node of the snapshot, in wire order.
    fn on_node(&mut self, node: &HwNode);
}

/// Which of [`WAKE_SOURCES`] ended the device manager's wait.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Woken {
    /// The hardware tree moved, so it is read again.
    Tree,
    /// The mount table moved. A move of the tree fires its own source, so the
    /// tree as last read still stands.
    Mounts,
    /// The system services moved: a service a channel or configuration was
    /// handed to may have restarted holding none of it.
    Services,
}

/// One wait-set member the device manager's wait is woken by, and the wake
/// it stands for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WakeSource {
    /// The kind of source.
    pub kind: WaitSourceKind,
    /// The source's id within its kind.
    pub id: u64,
    /// The wake it stands for.
    pub woken: Woken,
}

/// What the device manager's wait is woken by: the hardware tree; the mount
/// table — the root volume being mounted is when the administrator's
/// configuration on it becomes readable, and no tree move marks it; and the
/// system services, since a restarted network or audio service holds nothing
/// it was handed.
pub const WAKE_SOURCES: [WakeSource; 3] = [
    WakeSource {
        kind: WaitSourceKind::HardwareTree,
        id: 0,
        woken: Woken::Tree,
    },
    WakeSource {
        kind: WaitSourceKind::SystemNotice,
        id: NoticeTopic::Mounts.as_u32() as u64,
        woken: Woken::Mounts,
    },
    WakeSource {
        kind: WaitSourceKind::SystemNotice,
        id: NoticeTopic::Services.as_u32() as u64,
        woken: Woken::Services,
    },
];

/// Deadline [`run`] waits under while any deferred milestone is outstanding.
///
/// Every such milestone becomes reachable without a hardware-tree generation
/// bump: the driver-store catalogue when the boot floor has the system volume
/// up, and a device channel's hand-off when the network or audio service
/// claims its endpoint. Waiting indefinitely for a bump parks the service for
/// the rest of the boot on a platform whose tree never changes again (a device
/// tree enumerated once at boot, no hotplug), leaving the catalogue unfetched
/// or a discovered NIC or sound card attached to nothing. The bounded deadline
/// makes the retry this loop's own guarantee instead of a hope that some
/// unrelated node mutation happens to arrive.
///
/// It applies only while something is outstanding, and outstanding means
/// concrete work in hand — a discovered channel that did not bind, a loaded
/// policy the stack refused — never "nothing has appeared yet". So a machine
/// with no NIC, no sound card and no policy defers nothing and waits
/// indefinitely: this is a bounded wait for a milestone with no wake source,
/// not a poll. The value trades bring-up latency after a service appears
/// against wakes while it has not — the whole desktop and network bring-up
/// queues behind these milestones, so it is short.
const DEFERRED_RETRY_NS: u64 = 250_000_000;

/// The longest wait between retries of a milestone that keeps failing. Each
/// retry the deadline brings with the work still outstanding doubles the wait
/// up to this; a move of the tree, the mounts or the services resets it. A
/// service that is coming announces itself through the services notice, so
/// past the first few the timer is only a guard against a missed one.
const DEFERRED_RETRY_MAX_NS: u64 = 60_000_000_000;

/// Fetch the catalogue again while it is not yet the whole store, then — reading
/// the current tree through `tree` again (reporting and collecting its nodes)
/// only once it has moved since `read` was taken — unload the drivers of nodes
/// that left it and match-and-load each node through `store`.
///
/// The unload, match and channel passes run only when the node ids or the
/// roles the nodes serve differ from the last snapshot's, the catalogue just
/// arrived, or a channel hand-off is outstanding: a generation advance that
/// only recorded a node's fault-domain health, or asked for a re-evaluation,
/// changes nothing they act on. The configuration deliveries run on every
/// reaction.
///
/// Answers whether drivers are left to load, over the tree read again
/// ([`match_and_load`]): nothing but the unload and the loads was then done, and
/// the caller reacts again at once.
///
/// The kernel serves the store endpoint only once the boot floor has the system
/// volume up, so a fetch issued before then fails with the endpoint unbound, and it
/// answers one issued while it is still reading the store with what it has read.
/// Once it has read it all it bumps the hardware-tree generation; [`run`]'s own
/// bounded deadline ([`DEFERRED_RETRY_NS`]) guards the rest. Until the whole
/// catalogue is obtained, a node is bound only to a driver no other could outrank,
/// and otherwise observed and left unbound.
///
/// # Errors
///
/// Propagates the [`Errno`] from [`HwTreeService::read_tree`],
/// [`Errno::BadMagic`] for a snapshot the tree's one walk
/// ([`snapshot_nodes`]) refuses, and [`Errno::OutOfMemory`] when the
/// snapshot's working lists cannot be allocated; on any error no driver is
/// loaded or unloaded. A catalogue-fetch failure is
/// **not** propagated — it is fail-soft (logged, retried).
fn react_once<T: HwTreeService + Presence, C: DriverStoreCall>(
    tree: &mut T,
    store: &mut C,
    seams: &mut Seams<'_>,
    memory: &mut Memory,
    reply_buf: &mut [u8],
    sink: &dyn Sink,
) -> Result<bool, Errno> {
    let catalogue_arrived = fetch_missing_drivers(store, memory, reply_buf, sink);
    let read = &mut memory.read;
    let state = &mut memory.state;
    let handed = &mut memory.handed;
    if read.stale {
        read.again(tree)?;
        state.generation = read.generation;
    }
    let nodes = &read.nodes;
    let now_ns = tree.now_ns();
    state.now_ns = now_ns;
    let present = node_ids(nodes)?;
    let serving = serving_roles(nodes)?;
    let settled = settled_ids(nodes)?;
    // A node id is never reissued, so a snapshot with the same ids and serving
    // roles, no driver ended, no restart due and nothing left over from the
    // last pass gives the tree passes nothing to do.
    let restructured = core::mem::take(&mut memory.loads_left)
        || catalogue_arrived
        || present != state.observed
        || serving != state.serving
        || state.any_ended(nodes)
        || state.restart_due();
    // A driver settling changes nothing the match acts on, but it is when the
    // device's channels may be read.
    let channels_moved = restructured || settled != memory.settled || handed.channels_owed();
    if restructured {
        let moved = &mut || tree.has_moved();
        let catalogue = &memory.catalogue;
        let left = drive(
            nodes, &present, catalogue, store, reply_buf, state, sink, moved,
        )?;
        if left {
            memory.loads_left = true;
            read.stale = true;
            return Ok(true);
        }
    }
    // After the loads, during which a service may have started.
    handed.learn_starts(seams.peers);
    // Deliver the stack-wide `net.*` policy to the network stack once,
    // before binding any channel, so a freshly-bound interface adopts it at
    // construction. Fail-soft: an unreadable store (pre-unlock) or a stack
    // not yet up is retried on the next generation bump.
    deliver_network_settings(seams.netcfg, &mut handed.netconfig, seams.netstack, sink);
    audiobind::deliver_audio_baseline(seams.audiocfg, &mut handed.audiobind, seams.audiod, sink);
    if channels_moved {
        // Hand each device's channels to their services, fail-soft (a service
        // not yet up is retried).
        memory.live = live_channels(nodes, &settled);
        bind_channels(
            nodes,
            &memory.live,
            &mut handed.netbind,
            seams.netstack,
            sink,
        );
        audiobind::bind_new_channels(nodes, &mut handed.audiobind, seams.audiod, sink);
    }
    // After the hand-off, so an interface that bound this cycle is configured
    // in the same reaction.
    deliver_interface_configs(
        seams.netifcfg,
        &mut handed.netifconfig,
        &handed.netbind,
        seams.netstack,
        sink,
    );
    // After the configuration, so a radio is handed to the wireless service
    // under the name the stack now has for it.
    let names = radio_names(&handed.netbind, &handed.netifconfig);
    if channels_moved || names != memory.radio_names || handed.wlanbind.has_deferred_work() {
        memory.radio_names = names;
        bind_radios(
            &memory.live,
            &memory.radio_names,
            &mut handed.wlanbind,
            seams.wland,
            sink,
        );
    }
    memory.settled = settled;
    let channels_owed = handed.channels_owed();
    if memory.settle.observe(
        now_ns,
        memory.catalogue.whole,
        pending(nodes, state, channels_owed),
        sink,
    ) {
        tree.settled();
    }
    let moves = memory.devices.update(nodes, &state.observed, &present);
    for event in iter::repeat_n(SoundEvent::DeviceDetached, moves.left)
        .chain(iter::repeat_n(SoundEvent::DeviceAttached, moves.arrived))
    {
        tree.cue(event);
    }
    state.observed = present;
    state.serving = serving;
    Ok(false)
}

/// Unload the drivers of the nodes no longer `present`, then load one of `catalogue`
/// for each of `nodes` that wants it, answering whether any is left to load
/// ([`match_and_load`]).
///
/// Unloading goes first, so a device replaced between two reactions never has its
/// old and new driver running at once.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the candidate list cannot be allocated.
// As `match_and_load`, whose inputs these are.
#[allow(clippy::too_many_arguments)]
fn drive<C: DriverStoreCall>(
    nodes: &[HwNode],
    present: &[u32],
    catalogue: &Catalogue,
    store: &mut C,
    reply_buf: &mut [u8],
    state: &mut AutoloadState,
    sink: &dyn Sink,
    moved: &mut dyn FnMut() -> bool,
) -> Result<bool, Errno> {
    let mut candidates: Vec<DriverCandidate<'_>> = Vec::new();
    candidates
        .try_reserve_exact(catalogue.drivers.len())
        .map_err(|_| Errno::OutOfMemory)?;
    candidates.extend(catalogue.drivers.iter().map(CatalogueDriver::candidate));
    unload_vanished(
        &|id| present.binary_search(&id).is_ok(),
        store,
        reply_buf,
        state,
        sink,
    );
    Ok(match_and_load(
        nodes,
        catalogue,
        &candidates,
        store,
        reply_buf,
        state,
        sink,
        moved,
    ))
}

/// Fetch the driver-store catalogue while that held is not the whole store,
/// answering whether there is more in it.
///
/// Fail-soft: no store served yet (an unbound endpoint) or an unreadable store
/// loads nothing this cycle, and the service keeps observing and asks again on
/// the next re-evaluation.
fn fetch_missing_drivers<C: DriverStoreCall>(
    store: &mut C,
    memory: &mut Memory,
    reply_buf: &mut [u8],
    sink: &dyn Sink,
) -> bool {
    if memory.catalogue.whole {
        return false;
    }
    if let Ok(fetched) = fetch_catalogue(store, reply_buf) {
        let more = fetched != memory.catalogue;
        memory.catalogue = fetched;
        more
    } else {
        log_event(
            sink,
            &Event {
                level: Level::Warn,
                id: events::DRIVER_STORE_UNAVAILABLE,
                message: "driver-store catalogue unavailable; retrying on re-evaluation",
                fields: &[],
            },
        );
        false
    }
}

/// The name the stack has for each device's interface, which its radio is
/// handed to the wireless service under.
fn radio_names(
    netbind: &NetBindState,
    netifconfig: &NetIfConfigState,
) -> BTreeMap<u32, [u8; IF_NAME_LEN]> {
    netbind
        .nics()
        .map(|nic| (nic.device, netifconfig.name_of(nic)))
        .collect()
}

/// The hardware tree as last read: the buffer a read fills, which grows to
/// the tree and is kept, and the nodes decoded from it.
struct TreeRead {
    buf: Vec<u8>,
    nodes: Vec<HwNode>,
    generation: u64,
    /// The tree may have moved since: the next reaction reads it again.
    stale: bool,
}

impl TreeRead {
    /// Nothing read yet.
    const fn new() -> Self {
        Self {
            buf: Vec::new(),
            nodes: Vec::new(),
            generation: 0,
            stale: true,
        }
    }

    /// Read the tree from `tree` and decode it, reporting each node.
    fn again<T: HwTreeService>(&mut self, tree: &mut T) -> Result<(), Errno> {
        // A tree larger than the starting buffer is read in full, never refused.
        let len = read_snapshot(&mut self.buf, HW_TREE_READ_START, |buf| tree.read_tree(buf))?;
        let snapshot = snapshot_nodes(&self.buf[..len]).ok_or(Errno::BadMagic)?;
        let header = snapshot.header();
        self.nodes.clear();
        self.nodes
            .try_reserve_exact(snapshot.len())
            .map_err(|_| Errno::OutOfMemory)?;
        for node in snapshot {
            tree.on_node(&node);
            self.nodes.push(node);
        }
        tree.on_header(&header);
        self.generation = header.generation();
        self.stale = false;
        Ok(())
    }
}

/// What the boot's settling still waits on in `nodes`: each node a driver was
/// loaded for that has not settled, each node held for its supplier or owed a
/// restart, and the channel hand-offs a service was not yet up to take.
fn pending<'a>(
    nodes: &'a [HwNode],
    state: &'a AutoloadState,
    channels_owed: bool,
) -> impl Iterator<Item = Pending> + 'a {
    nodes
        .iter()
        .filter(|node| {
            let id = node.id();
            (state.bindings.contains_key(&id) && !node.is_settled())
                || matches!(
                    state.reported.get(&id),
                    Some(NodeReport::Held(_) | NodeReport::Restarting)
                )
        })
        .map(|node| Pending::Node(node.id()))
        .chain(channels_owed.then_some(Pending::Channels))
}

/// The ids of `nodes`, ascending.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the list cannot be allocated.
fn node_ids(nodes: &[HwNode]) -> Result<Vec<u32>, Errno> {
    let mut ids = Vec::new();
    ids.try_reserve_exact(nodes.len())
        .map_err(|_| Errno::OutOfMemory)?;
    ids.extend(nodes.iter().map(HwNode::id));
    ids.sort_unstable();
    Ok(ids)
}

/// The nodes of `nodes` serving any supplier role, ascending by id, each with
/// the roles it serves.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the list cannot be allocated.
fn serving_roles(nodes: &[HwNode]) -> Result<Vec<(u32, u8)>, Errno> {
    let serves = |node: &&HwNode| node.served_roles() != 0;
    let mut serving = Vec::new();
    serving
        .try_reserve_exact(nodes.iter().filter(serves).count())
        .map_err(|_| Errno::OutOfMemory)?;
    serving.extend(
        nodes
            .iter()
            .filter(serves)
            .map(|node| (node.id(), node.served_roles())),
    );
    serving.sort_unstable();
    Ok(serving)
}

/// Run the reactive match-and-load loop: read the tree, load a driver for
/// every matched node, and block until the generation advances to re-read
/// it, re-matching only when its node set or what its suppliers serve
/// changed.
///
/// * `tree` — the hardware-tree read/wait seam.
/// * `store` — the driver-store catalogue/load seam.
/// * `sink` — the audit sink every match/load decision is logged through.
/// * `reply_buf` — the buffer the catalogue and each load reply are received
///   into. The tree snapshot is read into a separate, service-owned
///   buffer that grows to fit the discovered tree (`read_tree_growing`), so the caller never picks a tree-size ceiling and a
///   load (writing `reply_buf`) never clobbers the snapshot mid-decode.
/// * `budget` — bounds the number of *reactions* to a wake: [`None`] runs for
///   the life of the service (the production device manager waits forever),
///   while [`Some(n)`](Some) returns [`Ok`] after `n` reactions — the bounded
///   form the host tests drive. The tree is read before the first wait and
///   again only on a wake for a move of the tree itself; a move of the mount
///   table or a deadline reacts over the tree as last read.
///
/// The catalogue is fetched lazily and again until it is the whole store: the kernel
/// store service binds its endpoint after the boot tree settles, so the first fetch
/// may fail, and answers with what it has read so far. The re-evaluations it triggers
/// when it binds and when it has read the store fetch again; the whole of the
/// static read-only store is not fetched twice.
///
/// Through `tree`'s [`Presence`] it announces the device manager's readiness
/// once the hardware present at boot has settled ([`BootSettle`]), and asks
/// for the sound of each removable device that arrives on a running machine
/// or leaves it ([`Devices`]).
///
/// # Errors
///
/// Returns the first [`Errno`] a *tree-seam* operation reports
/// ([`HwTreeService::read_tree`] / [`HwTreeService::wait_for_change`]), a
/// snapshot decode failure, or [`Errno::OutOfMemory`]; the loop is
/// fail-closed and never silently continues past such an error. A
/// catalogue-fetch failure is fail-soft, not propagated.
pub fn run<T: HwTreeService + Presence, C: DriverStoreCall>(
    tree: &mut T,
    store: &mut C,
    mut seams: Seams<'_>,
    sink: &dyn Sink,
    reply_buf: &mut [u8],
    budget: Option<u32>,
) -> Result<(), Errno> {
    let mut memory = Memory::new();
    while react_once(tree, store, &mut seams, &mut memory, reply_buf, sink)? {}
    let mut reactions = 0u32;
    let mut retry_ns = DEFERRED_RETRY_NS;
    loop {
        if budget.is_some_and(|max| reactions >= max) {
            return Ok(());
        }
        // Indefinite only when nothing is outstanding. A service claiming its
        // endpoint bumps no generation, so a channel the last pass could not
        // hand over is woken by nothing and would leave its device attached to
        // nothing for the life of the boot. Each deferral reports concrete
        // work in hand, so a machine with no such device still waits
        // indefinitely rather than polling.
        let outstanding = !memory.catalogue.whole
            || memory.handed.channels_owed()
            || memory.handed.netconfig.has_deferred_work();
        if !outstanding {
            retry_ns = DEFERRED_RETRY_NS;
        }
        let deferred_ns = if outstanding { retry_ns } else { u64::MAX };
        // Neither a settle wait lapsing nor a restart falling due changes a
        // generation.
        let now_ns = tree.now_ns();
        let settling_ns = memory
            .settle
            .deadline()
            .map_or(u64::MAX, |at| at.saturating_sub(now_ns));
        let restart_ns = memory
            .state
            .next_restart_ns()
            .map_or(u64::MAX, |at| at.saturating_sub(now_ns));
        let timeout_ns = deferred_ns.min(settling_ns).min(restart_ns);
        match tree.wait_for_change(timeout_ns) {
            Ok(woken) => {
                retry_ns = DEFERRED_RETRY_NS;
                match woken {
                    Woken::Tree => memory.read.stale = true,
                    Woken::Services => memory.handed.reoffer_restarted(seams.peers),
                    // The mount table moved: re-react over the tree as last
                    // read.
                    Woken::Mounts => {}
                }
            }
            // The deadline elapsed: re-react over the tree as last read, so the
            // deferred milestone is retried, and wait longer before the next.
            Err(Errno::TimedOut) => {
                if timeout_ns == deferred_ns {
                    retry_ns = retry_ns.saturating_mul(2).min(DEFERRED_RETRY_MAX_NS);
                }
            }
            Err(err) => return Err(err),
        }
        while react_once(tree, store, &mut seams, &mut memory, reply_buf, sink)? {}
        reactions += 1;
    }
}

/// What the device manager hands its findings to and reads its configuration
/// from, each behind a seam so the loop is host-testable.
pub struct Seams<'a> {
    /// The network stack: NIC channels, the stack-wide policy, each
    /// interface's configuration.
    pub netstack: &'a mut dyn NetstackBind,
    /// The wireless service: radios' control channels.
    pub wland: &'a mut dyn WlandBind,
    /// The audio service: sound devices' channels and their baseline.
    pub audiod: &'a mut dyn AudiodBind,
    /// Where the audio baseline is read.
    pub audiocfg: &'a mut dyn AudioBaselineSource,
    /// Where the stack-wide network policy is read.
    pub netcfg: &'a mut dyn NetworkConfigSource,
    /// Where each interface's configuration is read.
    pub netifcfg: &'a mut dyn NetworkInterfaceConfigSource,
    /// Which start of each service handed state is running.
    pub peers: &'a mut dyn Peers,
}

/// Which start of each service the device manager hands state to is running,
/// behind a seam so the policy is host-testable. The production
/// implementation reads each service's standing through the System
/// Information API's ungated service-state query.
pub trait Peers {
    /// How many times this boot has started the service named `service`: nought where
    /// it has not yet.
    ///
    /// # Errors
    ///
    /// The query's failure: the information service is not up, or the
    /// service manager knows no such service.
    fn incarnation(&mut self, service: &str) -> Result<u32, Errno>;
}

/// A service the device manager hands state to.
#[derive(Copy, Clone)]
enum Peer {
    Netstack,
    Wland,
    Audiod,
}

impl Peer {
    const ALL: [Self; 3] = [Self::Netstack, Self::Wland, Self::Audiod];

    /// Its name, as its bundle and the service manager have it.
    const fn service(self) -> &'static str {
        match self {
            Self::Netstack => "netstack",
            Self::Wland => "wland",
            Self::Audiod => "audiod",
        }
    }
}

/// Which start of `peer` is running, once it has been started and where that can be
/// read.
fn start_of(peer: Peer, peers: &mut dyn Peers) -> Option<u32> {
    let started = peers.incarnation(peer.service()).ok();
    started.filter(|&start| start > 0)
}

/// What the loop remembers from one reaction to the next.
struct Memory {
    /// The driver catalogue as last fetched: of no drivers, and not the whole, until
    /// the store answers.
    catalogue: Catalogue,
    handed: Handed,
    /// The per-node bindings and decisions, so a re-match of a changed tree
    /// re-logs only the nodes whose decision changed.
    state: AutoloadState,
    /// The last pass broke off with drivers left to load.
    loads_left: bool,
    settle: BootSettle,
    devices: Devices,
    /// The tree as last read, its buffer kept and grown to the tree.
    read: TreeRead,
    /// The settled nodes of the snapshot the channel passes last ran over.
    settled: Vec<u32>,
    /// Each device's live channels as the channel passes last read them.
    live: BTreeMap<u32, DeviceChannels>,
    /// The name each device's interface had when radios were last handed on.
    radio_names: BTreeMap<u32, [u8; IF_NAME_LEN]>,
}

impl Memory {
    fn new() -> Self {
        Self {
            catalogue: Catalogue::default(),
            handed: Handed::new(),
            state: AutoloadState::default(),
            loads_left: false,
            settle: BootSettle::default(),
            devices: Devices::default(),
            read: TreeRead::new(),
            settled: Vec::new(),
            live: BTreeMap::new(),
            radio_names: BTreeMap::new(),
        }
    }
}

/// What each [`Peer`] has been handed, and which start of it holds that.
struct Handed {
    /// Whether the stack-wide `net.*` policy has been delivered.
    netconfig: NetConfigState,
    /// Which per-interface configurations have been delivered.
    netifconfig: NetIfConfigState,
    /// Which NIC channels the network stack holds, and each device's name.
    netbind: NetBindState,
    /// Which radio control channels the wireless service holds.
    wlanbind: WlanBindState,
    /// Which sound channels the audio service holds.
    audiobind: AudioBindState,
    /// The start of each peer by its order in [`Peer::ALL`]; `None` where that is not
    /// known.
    starts: [Option<u32>; Peer::ALL.len()],
}

impl Handed {
    fn new() -> Self {
        Self {
            netconfig: NetConfigState::new(),
            netifconfig: NetIfConfigState::new(),
            netbind: NetBindState::new(),
            wlanbind: WlanBindState::default(),
            audiobind: AudioBindState::new(),
            starts: [None; Peer::ALL.len()],
        }
    }

    /// Learn which start runs of each peer that holds nothing yet, where that is not
    /// known. One that already does may have started afresh since, so what is read of
    /// it only now would not say whether it still holds that.
    fn learn_starts(&mut self, peers: &mut dyn Peers) {
        for peer in Peer::ALL {
            if self.starts[peer as usize].is_none() && !self.holds(peer) {
                self.starts[peer as usize] = start_of(peer, peers);
            }
        }
    }

    /// Whether `peer` has been handed anything.
    fn holds(&self, peer: Peer) -> bool {
        match peer {
            Peer::Netstack => {
                self.netbind.nics().next().is_some()
                    || self.netconfig.is_delivered()
                    || self.netifconfig.has_delivered()
            }
            Peer::Wland => self.wlanbind.records().next().is_some(),
            Peer::Audiod => self.audiobind.has_delivered(),
        }
    }

    /// Offer again to each peer that started afresh since it was last seen:
    /// a restarted service holds nothing it was handed, and one that did not
    /// restart is spared the repeats. A peer whose start cannot be read is
    /// offered again, as a restart would be.
    fn reoffer_restarted(&mut self, peers: &mut dyn Peers) {
        for peer in Peer::ALL {
            let running = start_of(peer, peers);
            let known = core::mem::replace(&mut self.starts[peer as usize], running);
            if running.is_none() || running != known {
                self.reoffer_to(peer);
            }
        }
    }

    /// Offer `peer` everything it is handed again.
    fn reoffer_to(&mut self, peer: Peer) {
        match peer {
            Peer::Netstack => {
                self.netbind.reoffer();
                self.netconfig.redeliver();
                self.netifconfig.redeliver();
            }
            Peer::Wland => self.wlanbind.reoffer(),
            Peer::Audiod => self.audiobind.reoffer(),
        }
    }

    /// Whether a channel hand-off is owed that no tree move will prompt.
    fn channels_owed(&self) -> bool {
        self.netbind.has_deferred_work()
            || self.wlanbind.has_deferred_work()
            || self.audiobind.has_deferred_work()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::frame_catalogue;
    use crate::testsink::RecordingSink;

    use alloc::vec;
    use core::cell::RefCell;

    use tairix_abi::blkio::FaultDomainState;
    use tairix_abi::driver_store::{
        encode_catalogue_reply, encode_load_reply, encode_unload_reply, CatalogueItem, StoreRequest,
    };
    use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HW_NODE_ROOT};
    use tairix_abi::{DriverBindKey, EXACT_BIND_PRIORITY};

    /// Encode `[HwTreeHeader][HwNode; n]` exactly as the kernel store does.
    fn encode(generation: u64, nodes: &[HwNode]) -> Vec<u8> {
        let mut blob = Vec::new();
        blob.extend_from_slice(&HwTreeHeader::new(generation, nodes.len() as u64).to_le_bytes());
        for node in nodes {
            blob.extend_from_slice(&node.to_le_bytes());
        }
        blob
    }

    fn input_node(id: u32, key: HwMatchKey) -> HwNode {
        let mut node = HwNode::new(id, 1, HwDeviceClass::Input);
        node.push_match_key(key).expect("key fits");
        node
    }

    /// A scripted hardware-tree seam: hands out a queued snapshot on each
    /// `read_tree`, records the generations it waited past and the node ids
    /// it reported, and fails closed once its script is exhausted.
    struct ScriptedTree {
        snapshots: Vec<Vec<u8>>,
        next: usize,
        waits: usize,
        /// The deadline each wait was asked to hold for, so a test can
        /// assert the loop never parks indefinitely on an outstanding fetch.
        waited_under: Vec<u64>,
        reported_nodes: Vec<u32>,
        wait_error: Option<Errno>,
        /// The monotonic clock, advanced by `tick` on every wait.
        clock: u64,
        tick: u64,
        /// How many times readiness was announced.
        settled: usize,
        /// Every sound asked for, in order.
        cues: Vec<SoundEvent>,
        /// The tree has moved each time it is asked about, up to this many.
        moves: usize,
    }

    impl ScriptedTree {
        fn new(snapshots: Vec<Vec<u8>>) -> Self {
            Self {
                snapshots,
                next: 0,
                waits: 0,
                waited_under: Vec::new(),
                reported_nodes: Vec::new(),
                wait_error: None,
                clock: 0,
                tick: 0,
                settled: 0,
                cues: Vec::new(),
                moves: 0,
            }
        }
    }

    impl Presence for ScriptedTree {
        fn now_ns(&mut self) -> u64 {
            self.clock
        }

        fn settled(&mut self) {
            self.settled += 1;
        }

        fn cue(&mut self, event: SoundEvent) {
            self.cues.push(event);
        }
    }

    impl HwTreeService for ScriptedTree {
        fn read_tree(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
            let snapshot = self.snapshots.get(self.next).ok_or(Errno::NotFound)?;
            self.next += 1;
            if buf.len() < snapshot.len() {
                return Err(Errno::BufferTooSmall);
            }
            buf[..snapshot.len()].copy_from_slice(snapshot);
            Ok(snapshot.len())
        }

        fn wait_for_change(&mut self, timeout_ns: u64) -> Result<Woken, Errno> {
            if let Some(err) = self.wait_error {
                return Err(err);
            }
            self.waits += 1;
            self.waited_under.push(timeout_ns);
            self.clock += self.tick;
            Ok(Woken::Tree)
        }

        fn has_moved(&mut self) -> bool {
            let moved = self.moves > 0;
            self.moves -= usize::from(moved);
            moved
        }

        fn on_header(&mut self, _header: &HwTreeHeader) {}

        fn on_node(&mut self, node: &HwNode) {
            self.reported_nodes.push(node.id());
        }
    }

    /// One load or unload a [`ScriptedStore`] served.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum StoreOp {
        Load { bundle_id: u32, node_id: u32 },
        Unload(u64),
    }

    /// A scripted driver-store seam: frames a fixed catalogue on a
    /// `Catalogue` request, records every `Load` and `Unload` in arrival
    /// order, and frames a per-load handle — the in-memory analogue of the
    /// kernel server's `build_reply`, so the client's framing round-trips
    /// against a real wire reply.
    struct ScriptedStore {
        catalogue: Vec<(u32, Vec<DriverBindKey>)>,
        ops: Vec<StoreOp>,
    }

    impl ScriptedStore {
        fn new(catalogue: Vec<(u32, Vec<DriverBindKey>)>) -> Self {
            Self {
                catalogue,
                ops: Vec::new(),
            }
        }

        /// Every load's `(bundle_id, node_id)`, in order.
        fn loads(&self) -> Vec<(u32, u32)> {
            self.ops
                .iter()
                .filter_map(|op| match *op {
                    StoreOp::Load { bundle_id, node_id } => Some((bundle_id, node_id)),
                    StoreOp::Unload(_) => None,
                })
                .collect()
        }

        /// Every unloaded handle, in order.
        fn unloads(&self) -> Vec<u64> {
            self.ops
                .iter()
                .filter_map(|op| match *op {
                    StoreOp::Unload(handle) => Some(handle),
                    StoreOp::Load { .. } => None,
                })
                .collect()
        }
    }

    impl DriverStoreCall for ScriptedStore {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            match StoreRequest::decode(request)? {
                StoreRequest::Catalogue => frame_catalogue(reply, &self.catalogue),
                StoreRequest::Load { bundle_id, node_id } => {
                    self.ops.push(StoreOp::Load { bundle_id, node_id });
                    // A distinct, non-zero handle per load: every load spawns
                    // its own instance, so handles are per-instance unique.
                    let seq = self.loads().len() as u64;
                    encode_load_reply(reply, 0x1000 + seq)
                }
                StoreRequest::Unload { handle } => {
                    self.ops.push(StoreOp::Unload(handle));
                    encode_unload_reply(reply)
                }
                // The reactive-loop tests drive the catalogue/load/unload
                // path only; a config request against this double carries no
                // file, so it answers the fail-closed `NotFound` the real
                // server sends for an absent file (the loop tests use no-op
                // config sources, so this is never reached in practice).
                StoreRequest::ReadConfig { .. } => {
                    tairix_abi::driver_store::encode_error_reply(reply, Errno::NotFound)
                }
            }
        }
    }

    /// A store whose catalogue fetch fails in band (the kernel framed an
    /// error reply, e.g. an unreadable store).
    struct FailingCatalogue;

    impl DriverStoreCall for FailingCatalogue {
        fn call(&mut self, _request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            tairix_abi::driver_store::encode_error_reply(reply, Errno::PermissionDenied)
        }
    }

    /// A no-op [`WlandBind`] for the loop tests, whose trees carry no radio.
    /// The hand-off policy itself is tested in `crate::wlanbind`.
    struct NoWland;
    impl WlandBind for NoWland {
        fn bind_device(
            &mut self,
            _endpoint: u64,
            _iface: &[u8; tairix_abi::net_ipc::IF_NAME_LEN],
            _channel: u32,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn unbind_device(&mut self, _channel: u32) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A no-op [`NetstackBind`] for the loop tests, whose hardware trees
    /// carry no `netchan` node — so `bind_channels` never calls it. The
    /// netchan hand-off policy itself is tested directly in `crate::netbind`.
    struct NoNetstack;
    impl NetstackBind for NoNetstack {
        fn unbind_driver(&mut self, _channel: u32) -> Result<(), Errno> {
            Ok(())
        }

        fn bind_driver(
            &mut self,
            _endpoint_id: u64,
            iface: &[u8; tairix_abi::net_ipc::IF_NAME_LEN],
            _node_location: u64,
            _channel: u32,
        ) -> Result<tairix_abi::net_ipc::BoundDriver, Errno> {
            Ok(tairix_abi::net_ipc::BoundDriver {
                mac: [2, 0, 0, 0, 0, 1],
                iface: *iface,
            })
        }

        fn apply_settings(
            &mut self,
            _settings: tairix_abi::net_ipc::NetworkSettings,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_interface_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetInterfaceConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_bond_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetBondConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A no-op [`AudiodBind`] for the loop tests, whose hardware trees carry
    /// no `audiochan` node — so the hand-off never calls it. The policy
    /// itself is tested directly in `crate::audiobind`.
    struct NoAudiod;
    impl AudiodBind for NoAudiod {
        fn bind_driver(&mut self, _endpoint_id: u64, _location: u64) -> Result<(), Errno> {
            Ok(())
        }

        fn unbind_driver(&mut self, _endpoint_id: u64) -> Result<(), Errno> {
            Ok(())
        }

        fn deliver_baseline(
            &mut self,
            _baseline: tairix_abi::audio::AudioBaseline,
        ) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A no-op [`AudioBaselineSource`] for the loop tests: it never yields a
    /// baseline. The delivery policy itself is tested in `crate::audiobind`.
    struct NoAudioBaseline;
    impl AudioBaselineSource for NoAudioBaseline {
        fn load(&mut self) -> Option<tairix_abi::audio::AudioBaseline> {
            None
        }
    }

    /// A no-op [`NetworkConfigSource`] for the loop tests: it never yields a
    /// policy, so `deliver_network_settings` is a no-op. The delivery policy
    /// itself is tested directly in `crate::netcfg`.
    struct NoConfig;
    impl NetworkConfigSource for NoConfig {
        fn load(&mut self) -> Option<tairix_abi::net_ipc::NetworkSettings> {
            None
        }
    }

    /// A no-op [`NetworkInterfaceConfigSource`] for the loop tests: it never
    /// yields a plan, so `deliver_interface_configs` is a no-op. The delivery
    /// policy itself is tested directly in `crate::netcfg`.
    struct NoIfConfig;
    impl NetworkInterfaceConfigSource for NoIfConfig {
        fn load(&mut self) -> Option<tairix_netconfig::InterfaceConfigPlan> {
            None
        }
    }

    /// Peers that never restart.
    struct SamePeers;
    impl Peers for SamePeers {
        fn incarnation(&mut self, _service: &str) -> Result<u32, Errno> {
            Ok(1)
        }
    }

    fn bind(priority: u16, key: HwMatchKey) -> DriverBindKey {
        DriverBindKey::new(priority, key)
    }

    #[test]
    fn the_first_cycle_loads_a_driver_for_every_matched_node() {
        let kbd = HwMatchKey::virtio(0x1234);
        let snapshot = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
            ],
        );
        let mut tree = ScriptedTree::new(vec![snapshot]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(0),
        )
        .expect("the initial cycle runs");

        // Node 2 matched bundle 7 and was loaded for that node id.
        assert_eq!(store.loads().as_slice(), &[(7, 2)]);
        assert!(
            sink.ids().contains(&events::NODE_BOUND.0),
            "{:?}",
            sink.ids()
        );
    }

    /// What a driver just loaded reveals is driven before what was only next in line,
    /// and the hardware has not settled while a driver is left to load.
    ///
    /// Regression: a pass loaded every driver of the tree as it was when it began, so
    /// a keyboard's bus waited behind a graphics driver to be so much as looked for.
    #[test]
    fn what_a_driver_reveals_is_driven_before_what_was_next_in_line() {
        let [bus, kbd, other] = [0xB0, 0x1234, 0x0757].map(HwMatchKey::virtio);
        let node = |id, class, key| {
            let mut node = HwNode::new(id, 1, class);
            node.push_match_key(key).expect("key fits");
            node.set_settled(true);
            node.set_driven(true);
            node
        };
        let found = [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            node(2, HwDeviceClass::Display, other),
            node(3, HwDeviceClass::Other, other),
            node(4, HwDeviceClass::Bus, bus),
            node(5, HwDeviceClass::Input, kbd),
        ];
        let first_reaction = |snapshots: Vec<Vec<u8>>| {
            let mut tree = ScriptedTree::new(snapshots);
            tree.moves = 1;
            let catalogue = [(1, bus), (2, kbd), (3, other)];
            let mut store = ScriptedStore::new(
                catalogue
                    .map(|(id, key)| (id, vec![DriverBindKey::new(5, key)]))
                    .to_vec(),
            );
            let done = run(
                &mut tree,
                &mut store,
                Seams {
                    netstack: &mut NoNetstack,
                    wland: &mut NoWland,
                    audiod: &mut NoAudiod,
                    audiocfg: &mut NoAudioBaseline,
                    netcfg: &mut NoConfig,
                    netifcfg: &mut NoIfConfig,
                    peers: &mut SamePeers,
                },
                &RecordingSink::new(),
                &mut [0u8; 4096],
                Some(0),
            );
            (done, store.loads(), tree.settled)
        };
        let before = encode(1, &found[..4]);
        assert_eq!(
            first_reaction(vec![before.clone(), encode(2, &found)]),
            (Ok(()), vec![(1, 4), (2, 5), (3, 3), (3, 2)], 1)
        );
        assert_eq!(
            first_reaction(vec![before]),
            (Err(Errno::NotFound), vec![(1, 4)], 0),
            "broken off, over a tree that is then gone"
        );
    }

    /// A removable device found as its bus came up makes no sound; one
    /// plugged in on the running machine is cued arriving and, pulled out,
    /// leaving — once each, though it is two nodes.
    #[test]
    fn a_removable_device_is_cued_once_each_way_and_a_boot_device_never() {
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let controller = HwNode::new(2, 1, HwDeviceClass::Bus);
        let usb = |id, address, hot| {
            let mut node = input_node(id, HwMatchKey::usb(0x046D, 0xC31C, 0x03_01_01));
            node.set_identity(id, 2);
            node.set_address(address);
            node.set_removable(true);
            node.admit_published(hot);
            node
        };
        let boot = [root, controller, usb(3, 0x11, false)];
        let plugged = [
            root,
            controller,
            usb(3, 0x11, false),
            usb(4, 0x21, true),
            usb(5, 0x21, true),
        ];
        let mut tree = ScriptedTree::new(vec![
            encode(1, &boot),
            encode(2, &plugged),
            encode(3, &boot),
        ]);
        let mut store = ScriptedStore::new(Vec::new());
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("every cycle runs");

        assert_eq!(
            tree.cues,
            [SoundEvent::DeviceAttached, SoundEvent::DeviceDetached]
        );
        assert_eq!(tree.settled, 1, "nothing was waited on");
    }

    /// A driver that never settles holds the device manager's readiness back
    /// for its budget alone, and the lapse is recorded.
    #[test]
    fn a_driver_that_never_settles_holds_readiness_back_for_its_budget() {
        let kbd = HwMatchKey::virtio(0x1234);
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let snapshot = encode(1, &[root, input_node(2, kbd)]);
        let mut tree = ScriptedTree::new(vec![snapshot.clone(), snapshot]);
        tree.tick = crate::SETTLE_BUDGET_NS;
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("both cycles run");

        assert_eq!(tree.waited_under, [crate::SETTLE_BUDGET_NS]);
        assert_eq!(tree.settled, 1);
        assert!(sink.ids().contains(&events::SETTLE_LAPSED.0));
    }

    /// A failed driver is reloaded when its restart falls due, though nothing
    /// in the tree changes to wake the loop.
    #[test]
    fn a_failed_driver_is_reloaded_when_due_with_no_tree_change() {
        let kbd = HwMatchKey::virtio(0x1234);
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let fresh = input_node(2, kbd);
        let mut failed = fresh;
        failed.set_driver_ending(tairix_abi::driver::DriverEnding::Failed);
        let ended = encode(2, &[root, failed]);
        let mut tree = ScriptedTree::new(vec![encode(1, &[root, fresh]), ended.clone(), ended]);
        tree.tick = crate::autoload::RESTART_DELAY_NS;
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("every cycle runs");

        assert_eq!(store.loads(), [(7, 2), (7, 2)]);
        assert_eq!(
            tree.waited_under.get(1),
            Some(&crate::autoload::RESTART_DELAY_NS),
            "the wait ends when the restart is due"
        );
    }

    /// A driver that ends before it settles, as one declining its node does,
    /// holds readiness back no longer than the reaction that sees it end.
    #[test]
    fn a_driver_that_ends_unsettled_holds_readiness_back_no_longer() {
        let kbd = HwMatchKey::virtio(0x1234);
        let nodes = [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            input_node(2, kbd),
        ];
        let mut tree = ScriptedTree::new(vec![encode(1, &nodes), encode(2, &nodes)]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("both cycles run");

        assert_eq!(store.loads(), [(7, 2)]);
        assert_eq!(tree.settled, 1);
        assert!(sink.ids().contains(&events::NODE_DRIVER_ENDED.0));
        assert!(!sink.ids().contains(&events::SETTLE_LAPSED.0));
    }

    #[test]
    fn an_unmatched_node_is_left_unbound_and_never_loaded() {
        // `NODE_UNBOUND` is a `Debug` record (filtered out on a default `Info`
        // boot); lower the threshold so the test observes it.
        tairix_log::set_max_level(tairix_log::Level::Trace);
        let snapshot = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, HwMatchKey::virtio(0xFFFF)),
            ],
        );
        let mut tree = ScriptedTree::new(vec![snapshot]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, HwMatchKey::virtio(0x1234))])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(0),
        )
        .expect("the initial cycle runs");

        assert!(store.loads().is_empty(), "no node matched");
        assert!(sink.ids().contains(&events::NODE_UNBOUND.0));
    }

    #[test]
    fn a_bundle_matched_by_two_nodes_loads_one_instance_per_node() {
        let key = HwMatchKey::compatible(b"arm,pl011").expect("compatible fits");
        let snapshot = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                {
                    let mut n = HwNode::new(2, 1, HwDeviceClass::Serial);
                    n.push_match_key(key).expect("key fits");
                    n
                },
                {
                    let mut n = HwNode::new(3, 1, HwDeviceClass::Serial);
                    n.push_match_key(key).expect("key fits");
                    n
                },
            ],
        );
        let mut tree = ScriptedTree::new(vec![snapshot]);
        let mut store = ScriptedStore::new(vec![(4, vec![bind(2, key)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(0),
        )
        .expect("the initial cycle runs");

        // The regression for the QEMU virtio keyboard+mouse pair: bundle 4
        // is loaded once per matched node — the kernel grants each spawned
        // instance exactly its own node's resources, so a shared load would
        // leave the second device granted to no one and silently dead.
        assert_eq!(store.loads().as_slice(), &[(4, 2), (4, 3)]);
        assert_eq!(
            sink.ids()
                .iter()
                .filter(|&&id| id == events::NODE_BOUND.0)
                .count(),
            2
        );
    }

    #[test]
    fn a_reaction_reloads_only_a_newly_appeared_node() {
        let kbd = HwMatchKey::virtio(0x1234);
        let net = HwMatchKey::virtio(0x0001);
        let first = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
            ],
        );
        let second = encode(
            2,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
                {
                    let mut n = HwNode::new(3, 1, HwDeviceClass::Network);
                    n.push_match_key(net).expect("key fits");
                    n
                },
            ],
        );
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)]), (8, vec![bind(5, net)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        // The keyboard (bundle 7) is loaded only once across both cycles;
        // the appeared network node loads bundle 8 on the reaction.
        assert_eq!(store.loads().as_slice(), &[(7, 2), (8, 3)]);
        assert_eq!(tree.waits, 1);
    }

    #[test]
    fn a_reaction_unloads_a_driver_whose_bound_node_vanished() {
        // Hot-removal: a node bound on the first cycle disappears on the
        // reaction (the device was unplugged), so the device manager asks the
        // kernel to unload exactly its driver and nothing else.
        let kbd = HwMatchKey::virtio(0x1234);
        let first = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
            ],
        );
        // The keyboard node is gone at the next generation.
        let second = encode(2, &[HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root)]);
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        // Bundle 7 loaded with the first sequential handle (`0x1001`) on the
        // first cycle, and that exact handle is unloaded when its node
        // vanished.
        assert_eq!(store.loads().as_slice(), &[(7, 2)]);
        assert_eq!(store.unloads().as_slice(), &[0x1001]);
        assert!(sink.ids().contains(&events::NODE_UNLOADED.0));
    }

    #[test]
    fn a_vanished_child_is_unloaded_at_once_even_while_its_owner_is_recovering() {
        // A node that leaves the tree never comes back under its id, and no bus
        // driver drops a child across its own reset, so the controller being
        // mid-recovery is no reason to keep the child's driver: a driver kept
        // for a node that is gone would sit beside the one loaded for the node
        // that replaces it, both on the same transport.
        let kbd = HwMatchKey::virtio(0x1234);
        let mut controller = HwNode::new(2, 1, HwDeviceClass::Bus);
        let mut child = HwNode::new(3, 2, HwDeviceClass::Input);
        child.push_match_key(kbd).expect("key fits");
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let first = encode(1, &[root, controller, child]);
        controller.set_fault_health(FaultDomainState::Recovering);
        let second = encode(2, &[root, controller]);
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        assert_eq!(store.loads().as_slice(), &[(7, 3)]);
        assert_eq!(
            store.unloads().as_slice(),
            &[0x1001],
            "the child's driver is unloaded in the reaction that saw it go"
        );
    }

    #[test]
    fn a_reaction_with_no_vanished_node_unloads_nothing() {
        // A generation bump that drops no bound node (here a settled tree
        // re-observed) must unload nothing — only a *vanished* bound node
        // triggers a teardown.
        let kbd = HwMatchKey::virtio(0x1234);
        let snapshot_nodes = [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            input_node(2, kbd),
        ];
        let first = encode(1, &snapshot_nodes);
        let second = encode(2, &snapshot_nodes);
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        // The keyboard stays bound across both cycles; nothing is unloaded.
        assert_eq!(store.loads().as_slice(), &[(7, 2)]);
        assert!(store.unloads().is_empty());
        assert!(!sink.ids().contains(&events::NODE_UNLOADED.0));
    }

    #[test]
    fn a_vanished_then_reattached_node_unloads_then_reloads() {
        // Re-plug works with no reboot: a bound node vanishes (unload), then
        // the device comes back under a fresh node id at a later generation
        // (re-load) — the symmetric connect/disconnect path the same
        // generation-bump loop drives.
        let kbd = HwMatchKey::virtio(0x1234);
        let present = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
            ],
        );
        let gone = encode(2, &[HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root)]);
        let again = encode(
            3,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(3, kbd),
            ],
        );
        let mut tree = ScriptedTree::new(vec![present, gone, again]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("two reactions");

        // Loaded on cycle 1, unloaded on cycle 2 (node gone), and loaded for
        // the re-attached device's new node on cycle 3.
        assert_eq!(store.loads().as_slice(), &[(7, 2), (7, 3)]);
        assert_eq!(store.unloads().as_slice(), &[0x1001]);
    }

    #[test]
    fn a_replaced_device_loses_its_old_driver_before_the_new_one_loads() {
        // A device unplugged and replugged between two reactions comes back
        // as a new node in the same snapshot. Loading first would run the old
        // and the new driver on one device at once.
        let kbd = HwMatchKey::virtio(0x1234);
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let first = encode(1, &[root, input_node(2, kbd)]);
        let second = encode(2, &[root, input_node(3, kbd)]);
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        assert_eq!(
            store.ops,
            [
                StoreOp::Load {
                    bundle_id: 7,
                    node_id: 2
                },
                StoreOp::Unload(0x1001),
                StoreOp::Load {
                    bundle_id: 7,
                    node_id: 3
                },
            ]
        );
    }

    #[test]
    fn a_reaction_that_changes_no_node_id_is_not_rematched() {
        // Only a node's fault-domain health changes under its id, so a
        // snapshot with the last one's ids is not re-matched. The second
        // snapshot also swaps the unmatched node's key for one that would
        // match — an input no real tree produces — so a re-match would show.
        let kbd = HwMatchKey::virtio(0x1234);
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let mut controller = HwNode::new(2, 1, HwDeviceClass::Bus);
        let first = encode(
            1,
            &[root, controller, input_node(3, HwMatchKey::virtio(0xFFFF))],
        );
        controller.set_fault_health(FaultDomainState::Recovering);
        let second = encode(2, &[root, controller, input_node(3, kbd)]);
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, kbd)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        assert!(
            store.ops.is_empty(),
            "the second snapshot was not re-matched"
        );
        assert_eq!(tree.reported_nodes, [1, 2, 3, 1, 2, 3], "both were read");
    }

    /// A supplier that starts serving changes no node id, yet the consumer
    /// held for it is loaded on that very reaction rather than at the next
    /// unrelated change to the tree.
    #[test]
    fn a_consumer_held_for_its_supplier_loads_once_the_supplier_serves() {
        use crate::autoload::{linked, CONSUMER_KEY, SUPPLIER_KEY};
        use tairix_abi::hwlink::LinkRole;
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let consumer = linked(2, CONSUMER_KEY, &[5]);
        let supplier = linked(5, SUPPLIER_KEY, &[]);
        let mut admitted = supplier;
        admitted.set_driven(true);
        let mut serving = admitted;
        serving.set_serves(LinkRole::Clock, true);
        let mut tree = ScriptedTree::new(vec![
            encode(1, &[root, consumer, supplier]),
            encode(2, &[root, consumer, admitted]),
            encode(3, &[root, consumer, serving]),
        ]);
        let mut store = ScriptedStore::new(vec![
            (7, vec![bind(5, CONSUMER_KEY)]),
            (8, vec![bind(5, SUPPLIER_KEY)]),
        ]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("every reaction runs");

        assert_eq!(
            store.ops,
            [
                StoreOp::Load {
                    bundle_id: 8,
                    node_id: 5
                },
                StoreOp::Load {
                    bundle_id: 7,
                    node_id: 2
                },
            ]
        );
    }

    #[test]
    fn a_reaction_does_not_relog_an_unchanged_unbound_node() {
        // `NODE_UNBOUND` is a `Debug` record (filtered out on a default `Info`
        // boot); lower the threshold so the test observes it.
        tairix_log::set_max_level(tairix_log::Level::Trace);
        let unmatched = HwMatchKey::virtio(0xFFFF);
        let first = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, unmatched),
            ],
        );
        // The same node set at a later generation: a genuine re-evaluation
        // (the tree generation advanced) that changes nothing about node 2.
        let second = encode(
            2,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, unmatched),
            ],
        );
        let mut tree = ScriptedTree::new(vec![first, second]);
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, HwMatchKey::virtio(0x1234))])]);
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("one reaction");

        // Node 2 is unbound in both evaluations, but the unbound decision is
        // logged exactly once — a re-evaluation of a settled tree must not
        // re-flood the diagnostic log.
        assert_eq!(
            sink.ids()
                .iter()
                .filter(|&&id| id == events::NODE_UNBOUND.0)
                .count(),
            1,
            "an unchanged unbound node must not be re-logged on re-evaluation"
        );
    }

    #[test]
    fn a_failed_catalogue_fetch_is_fail_soft_and_still_observes() {
        // `NODE_UNBOUND` is a `Debug` record (filtered out on a default `Info`
        // boot); lower the threshold so the test observes it.
        tairix_log::set_max_level(tairix_log::Level::Trace);
        let snapshot = encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, HwMatchKey::virtio(0x1234)),
            ],
        );
        let mut tree = ScriptedTree::new(vec![snapshot]);
        let mut store = FailingCatalogue;
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(0),
        )
        .expect("a failed catalogue fetch does not abort the loop");

        // The store-unavailable event is logged and the node is observed and
        // (with an empty catalogue) left unbound — never an error.
        assert!(sink.ids().contains(&events::DRIVER_STORE_UNAVAILABLE.0));
        assert!(sink.ids().contains(&events::NODE_UNBOUND.0));
        assert_eq!(tree.reported_nodes, vec![1, 2]);
    }

    #[test]
    fn run_fails_closed_when_the_initial_read_fails() {
        let mut tree = ScriptedTree::new(Vec::new());
        let mut store = ScriptedStore::new(Vec::new());
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];
        assert_eq!(
            run(
                &mut tree,
                &mut store,
                Seams {
                    netstack: &mut NoNetstack,
                    wland: &mut NoWland,
                    audiod: &mut NoAudiod,
                    audiocfg: &mut NoAudioBaseline,
                    netcfg: &mut NoConfig,
                    netifcfg: &mut NoIfConfig,
                    peers: &mut SamePeers,
                },
                &sink,
                &mut reply_buf,
                None
            ),
            Err(Errno::NotFound)
        );
        assert_eq!(tree.waits, 0);
    }

    #[test]
    fn run_fails_closed_when_the_wait_fails() {
        let snapshot = encode(1, &[HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root)]);
        let mut tree = ScriptedTree::new(vec![snapshot]);
        tree.wait_error = Some(Errno::NotImplemented);
        let mut store = ScriptedStore::new(Vec::new());
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];
        assert_eq!(
            run(
                &mut tree,
                &mut store,
                Seams {
                    netstack: &mut NoNetstack,
                    wland: &mut NoWland,
                    audiod: &mut NoAudiod,
                    audiocfg: &mut NoAudioBaseline,
                    netcfg: &mut NoConfig,
                    netifcfg: &mut NoIfConfig,
                    peers: &mut SamePeers,
                },
                &sink,
                &mut reply_buf,
                None
            ),
            Err(Errno::NotImplemented)
        );
    }

    /// A hardware-tree seam serving one fixed snapshot: it fails closed with
    /// [`Errno::BufferTooSmall`] (without consuming anything) until the
    /// caller's buffer is large enough, then copies the whole snapshot out —
    /// the double for exercising [`read_tree_growing`]'s grow-and-retry. `reads` counts every `read_tree` call so a test
    /// can assert a grow actually happened.
    /// A tree double that announces and cues nothing, on a clock that never
    /// moves: for the tests about loading alone.
    macro_rules! quiet_presence {
        ($tree:ty) => {
            impl Presence for $tree {
                fn now_ns(&mut self) -> u64 {
                    0
                }
                fn settled(&mut self) {}
                fn cue(&mut self, _event: SoundEvent) {}
            }
        };
    }

    struct FixedSnapshotTree {
        snapshot: Vec<u8>,
        reads: usize,
        /// What each wait reports moved, in turn; the tree once these run out.
        woken: Vec<Woken>,
    }

    quiet_presence!(FixedSnapshotTree);

    impl HwTreeService for FixedSnapshotTree {
        fn read_tree(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
            self.reads += 1;
            if buf.len() < self.snapshot.len() {
                return Err(Errno::BufferTooSmall);
            }
            buf[..self.snapshot.len()].copy_from_slice(&self.snapshot);
            Ok(self.snapshot.len())
        }

        fn wait_for_change(&mut self, _timeout_ns: u64) -> Result<Woken, Errno> {
            Ok(if self.woken.is_empty() {
                Woken::Tree
            } else {
                self.woken.remove(0)
            })
        }

        fn has_moved(&mut self) -> bool {
            false
        }

        fn on_header(&mut self, _header: &HwTreeHeader) {}

        fn on_node(&mut self, _node: &HwNode) {}
    }

    #[test]
    fn run_reads_a_tree_larger_than_the_initial_buffer_and_loads_the_match() {
        // The metal scaling case: a real board's full firmware tree is far
        // larger than QEMU `virt`'s handful of nodes, so the service's own
        // snapshot buffer (which starts empty, sizes to
        // `HW_TREE_READ_START`, then grows) must grow before the
        // discovered tree fits — and still load the matched node, rather than
        // failing closed and being relaunched.
        let target = HwMatchKey::virtio(0x9999);
        let mut nodes = vec![HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root)];
        for id in 2..220u32 {
            nodes.push(input_node(id, HwMatchKey::virtio(0x1_0000 + id)));
        }
        nodes.push(input_node(900, target));
        let snapshot = encode(1, &nodes);
        assert!(
            snapshot.len() > HW_TREE_READ_START,
            "the test tree must exceed the initial buffer to exercise the grow"
        );
        let mut tree = FixedSnapshotTree {
            snapshot,
            reads: 0,
            woken: Vec::new(),
        };
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, target)])]);
        let sink = RecordingSink::new();
        // Heap-allocated (not a 64 KiB stack array) so the test matches the
        // production reply-buffer size without a large-stack-array lint.
        let mut reply_buf = vec![0u8; 64 * 1024];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(0),
        )
        .expect("the cycle runs after the buffer grows to fit the tree");

        // The one matching node (900) loaded bundle 7; the grow happened.
        assert_eq!(store.loads().as_slice(), &[(7, 900)]);
        assert!(
            tree.reads > 1,
            "the snapshot should not have fit the initial buffer"
        );
    }

    /// A move of the mount table re-reacts over the tree as last read: only a
    /// move of the tree is read again, and a node already loaded is not loaded
    /// twice.
    #[test]
    fn a_mount_table_move_reacts_over_the_tree_as_last_read() {
        let target = HwMatchKey::virtio(0x4242);
        let nodes = vec![
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            input_node(2, target),
        ];
        let snapshot = encode(1, &nodes);
        assert!(snapshot.len() <= HW_TREE_READ_START, "one read holds it");
        let mut tree = FixedSnapshotTree {
            snapshot,
            reads: 0,
            woken: vec![Woken::Mounts, Woken::Mounts, Woken::Tree],
        };
        let mut store = ScriptedStore::new(vec![(7, vec![bind(5, target)])]);
        let sink = RecordingSink::new();
        let mut reply_buf = vec![0u8; 64 * 1024];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(3),
        )
        .expect("every reaction runs");
        assert_eq!(
            tree.reads, 2,
            "the first reaction's read, then the tree's move"
        );
        assert_eq!(store.loads().as_slice(), &[(7, 2)]);
    }

    /// A network stack counting the channels handed to it.
    #[derive(Default)]
    struct CountsBinds {
        binds: RefCell<Vec<u32>>,
        /// Offers it is not up for yet.
        absent: usize,
    }

    impl NetstackBind for CountsBinds {
        fn unbind_driver(&mut self, _channel: u32) -> Result<(), Errno> {
            Ok(())
        }

        fn bind_driver(
            &mut self,
            _endpoint_id: u64,
            iface: &[u8; tairix_abi::net_ipc::IF_NAME_LEN],
            _node_location: u64,
            channel: u32,
        ) -> Result<tairix_abi::net_ipc::BoundDriver, Errno> {
            if self.absent > 0 {
                self.absent -= 1;
                return Err(Errno::NotFound);
            }
            self.binds.borrow_mut().push(channel);
            Ok(tairix_abi::net_ipc::BoundDriver {
                mac: [2, 0, 0, 0, 0, 1],
                iface: *iface,
            })
        }

        fn apply_settings(
            &mut self,
            _settings: tairix_abi::net_ipc::NetworkSettings,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_interface_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetInterfaceConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_bond_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetBondConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A NIC whose driver has settled: its device node `device` and the
    /// channel `channel` it published, carrying `endpoint`.
    fn settled_nic(device: u32, channel: u32, endpoint: u64) -> [HwNode; 2] {
        let mut nic = HwNode::new(device, HW_NODE_ROOT, HwDeviceClass::Network);
        nic.set_settled(true);
        let mut published = crate::netbind::netchan_node(channel, endpoint);
        published.set_identity(channel, device);
        [nic, published]
    }

    /// A peer `restarted` starts afresh after the device manager first looks:
    /// every later look sees its next start. Any other peer never restarts,
    /// and one `unreadable` cannot be read after the first look.
    struct Restarts {
        restarted: &'static str,
        unreadable: &'static str,
        looked: alloc::collections::BTreeSet<&'static str>,
    }

    impl Restarts {
        fn new(restarted: &'static str) -> Self {
            Self {
                restarted,
                unreadable: "",
                looked: alloc::collections::BTreeSet::new(),
            }
        }
    }

    impl Peers for Restarts {
        fn incarnation(&mut self, service: &str) -> Result<u32, Errno> {
            let name = Peer::ALL
                .iter()
                .map(|peer| peer.service())
                .find(|&name| name == service)
                .expect("a peer");
            let again = !self.looked.insert(name);
            if again && name == self.unreadable {
                return Err(Errno::NotFound);
            }
            Ok(if again && name == self.restarted {
                2
            } else {
                1
            })
        }
    }

    /// Regression: nothing offered a restarted network stack the channels it
    /// had lost, so its NICs stayed attached to nothing for the boot. A move
    /// of the services in which the stack started afresh offers every live
    /// channel again; a mount does not.
    #[test]
    fn a_move_of_the_services_offers_every_channel_again() {
        let [nic, channel] = settled_nic(3, 2, 0xABCD);
        let nodes = vec![
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            nic,
            channel,
        ];
        let mut tree = FixedSnapshotTree {
            snapshot: encode(1, &nodes),
            reads: 0,
            woken: vec![Woken::Mounts, Woken::Services],
        };
        let mut store = ScriptedStore::new(Vec::new());
        let mut netstack = CountsBinds::default();
        let sink = RecordingSink::new();
        let mut reply_buf = vec![0u8; 64 * 1024];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut Restarts::new("netstack"),
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("every reaction runs");
        assert_eq!(*netstack.binds.borrow(), vec![2, 2]);
    }

    /// The radio, its frames bound to the stack and its control to the
    /// wireless service, as a settled driver publishes them.
    fn settled_radio() -> Vec<u8> {
        use tairix_abi::driver::wlan_channel::WLANCHAN_NODE_COMPATIBLE;
        use tairix_abi::hwtree::{HwMatchKey, HwResource};

        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let [radio, frames] = settled_nic(3, 4, 0xABCD);
        let mut control = HwNode::new(5, 3, HwDeviceClass::Network);
        control
            .push_match_key(HwMatchKey::compatible(WLANCHAN_NODE_COMPATIBLE).expect("key"))
            .expect("room");
        control
            .push_resource(HwResource::endpoint(0xABCE))
            .expect("room");
        encode(1, &[root, radio, frames, control])
    }

    /// Run the loop over [`settled_radio`] through one move of the services,
    /// answering each peer's start from `peers`: what the stack was handed,
    /// and what the wireless service was.
    fn after_a_move_of_the_services(
        peers: &mut dyn Peers,
    ) -> (Vec<u32>, Vec<(u32, [u8; tairix_abi::net_ipc::IF_NAME_LEN])>) {
        let mut tree = FixedSnapshotTree {
            snapshot: settled_radio(),
            reads: 0,
            woken: vec![Woken::Services],
        };
        let mut store = ScriptedStore::new(Vec::new());
        let mut netstack = CountsBinds::default();
        let mut wland = CountsDevices::default();
        let sink = RecordingSink::new();
        let mut reply_buf = vec![0u8; 64 * 1024];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut wland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("both reactions run");
        (netstack.binds.into_inner(), wland.binds)
    }

    /// Regression: any move of the services offered every service everything
    /// again, so a boot paid IPCs in proportion to its services times its
    /// devices. Only the service that started afresh is offered again.
    #[test]
    fn a_move_of_the_services_offers_again_only_to_the_one_that_restarted() {
        let (stack, radios) = after_a_move_of_the_services(&mut Restarts::new("wland"));
        assert_eq!(stack, vec![4], "the stack did not restart");
        assert_eq!(radios.len(), 2, "the wireless service did: {radios:?}");

        let (stack, radios) = after_a_move_of_the_services(&mut Restarts::new(""));
        assert_eq!((stack.len(), radios.len()), (1, 1), "nobody restarted");
    }

    /// A peer whose start cannot be read is offered everything again, as a
    /// restart would be: the cost of a repeat it answers as before.
    #[test]
    fn a_peer_whose_start_cannot_be_read_is_offered_again() {
        let mut peers = Restarts::new("");
        peers.unreadable = "netstack";
        let (stack, radios) = after_a_move_of_the_services(&mut peers);
        assert_eq!(stack, vec![4, 4]);
        assert_eq!(radios.len(), 1);
    }

    /// Peers whose start is answered as `answers` has it, each peer's own looks counted
    /// and the last answer standing.
    struct Answers<'a> {
        answers: &'a [Result<u32, Errno>],
        looks: BTreeMap<Vec<u8>, usize>,
    }

    impl Peers for Answers<'_> {
        fn incarnation(&mut self, service: &str) -> Result<u32, Errno> {
            let looks = self.looks.entry(service.as_bytes().to_vec()).or_default();
            let answer = self.answers[(*looks).min(self.answers.len() - 1)];
            *looks += 1;
            answer
        }
    }

    /// What the stack was handed of [`settled_radio`], and how often the wireless service
    /// was handed its half, over the moves `woken`: the stack absent for its first
    /// `absent` offers, and each peer's start as `answers` has it.
    fn handed_over(
        woken: &[Woken],
        absent: usize,
        answers: &[Result<u32, Errno>],
    ) -> (Vec<u32>, usize) {
        let mut tree = FixedSnapshotTree {
            snapshot: settled_radio(),
            reads: 0,
            woken: woken.to_vec(),
        };
        let mut netstack = CountsBinds {
            absent,
            ..CountsBinds::default()
        };
        let mut wland = CountsDevices::default();
        run(
            &mut tree,
            &mut ScriptedStore::new(Vec::new()),
            Seams {
                netstack: &mut netstack,
                wland: &mut wland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut Answers {
                    answers,
                    looks: BTreeMap::new(),
                },
            },
            &RecordingSink::new(),
            &mut vec![0u8; 64 * 1024],
            u32::try_from(woken.len()).ok(),
        )
        .expect("every reaction runs");
        (netstack.binds.into_inner(), wland.binds.len())
    }

    /// The device manager starts before the services it hands channels to and before the
    /// one that says which start of each runs, so at first nobody can say, or a service
    /// has yet to start. What it learns by the time it hands one anything is no restart.
    ///
    /// Regression: every service was offered everything a second time once any had moved,
    /// and an audio service with two devices refused itself the port of the second.
    #[test]
    fn a_peer_first_known_when_it_is_handed_its_channels_is_not_offered_them_again() {
        let moves = [Woken::Tree, Woken::Services, Woken::Services];
        for unknown in [Err(Errno::NotFound), Ok(0)] {
            assert_eq!(
                handed_over(&moves, 1, &[unknown, Ok(1)]),
                (vec![4], 1),
                "{unknown:?}"
            );
        }
        assert_eq!(
            handed_over(&moves, 1, &[Err(Errno::NotFound), Ok(1), Ok(2)]),
            (vec![4, 4], 2),
            "a restart since then is one"
        );
    }

    /// A store each of whose loads takes long enough for the services to start.
    struct SlowStore<'a> {
        store: ScriptedStore,
        services_up: &'a core::cell::Cell<bool>,
    }

    impl DriverStoreCall for SlowStore<'_> {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            if matches!(StoreRequest::decode(request)?, StoreRequest::Load { .. }) {
                self.services_up.set(true);
            }
            self.store.call(request, reply)
        }
    }

    /// Every peer in its first start once the services are up, and nobody to say so
    /// before.
    struct UpWithTheServices<'a>(&'a core::cell::Cell<bool>);

    impl Peers for UpWithTheServices<'_> {
        fn incarnation(&mut self, _service: &str) -> Result<u32, Errno> {
            if self.0.get() {
                Ok(1)
            } else {
                Err(Errno::NotFound)
            }
        }
    }

    /// Which start of a peer runs is asked right before it is handed anything: a pass
    /// may load drivers for longer than the services take to start.
    #[test]
    fn a_peer_that_starts_while_drivers_load_is_known_when_it_is_handed_its_channels() {
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let [nic, frames] = settled_nic(3, 4, 0xABCD);
        let key = HwMatchKey::virtio(0xB0);
        let mut bus = HwNode::new(5, 1, HwDeviceClass::Bus);
        bus.push_match_key(key).expect("room");
        bus.set_settled(true);
        let mut tree = FixedSnapshotTree {
            snapshot: encode(1, &[root, nic, frames, bus]),
            reads: 0,
            woken: vec![Woken::Services],
        };
        let services_up = core::cell::Cell::new(false);
        let mut store = SlowStore {
            store: ScriptedStore::new(vec![(7, vec![DriverBindKey::new(5, key)])]),
            services_up: &services_up,
        };
        let mut netstack = CountsBinds::default();
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut UpWithTheServices(&services_up),
            },
            &RecordingSink::new(),
            &mut vec![0u8; 64 * 1024],
            Some(1),
        )
        .expect("both reactions run");
        assert_eq!(store.store.loads(), vec![(7, 5)]);
        assert_eq!(*netstack.binds.borrow(), vec![4], "once");
    }

    /// A service handed its channels while nobody could say which start of it runs may
    /// have started afresh by the time somebody can, so it is offered them again: once.
    #[test]
    fn a_peer_handed_its_channels_unknown_is_offered_them_again_once_it_is_known() {
        let moves = [Woken::Mounts, Woken::Services, Woken::Services];
        assert_eq!(
            handed_over(&moves, 0, &[Err(Errno::NotFound), Ok(1)]),
            (vec![4, 4], 2)
        );
    }

    /// Records the radios handed to the wireless service.
    #[derive(Default)]
    struct CountsDevices {
        binds: Vec<(u32, [u8; tairix_abi::net_ipc::IF_NAME_LEN])>,
    }

    impl WlandBind for CountsDevices {
        fn bind_device(
            &mut self,
            _endpoint: u64,
            iface: &[u8; tairix_abi::net_ipc::IF_NAME_LEN],
            channel: u32,
        ) -> Result<(), Errno> {
            self.binds.push((channel, *iface));
            Ok(())
        }

        fn unbind_device(&mut self, _channel: u32) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A driver settling adds no node, yet it is when a radio's channels may
    /// be read: the reaction to it hands the frames to the stack as `wlan0`
    /// and the control to the wireless service under the same name.
    #[test]
    fn a_radio_is_handed_over_once_its_driver_settles() {
        use tairix_abi::driver::wlan_channel::WLANCHAN_NODE_COMPATIBLE;
        use tairix_abi::hwtree::{HwMatchKey, HwResource};

        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let [mut radio, frames] = settled_nic(3, 4, 0xABCD);
        let mut control = HwNode::new(5, 3, HwDeviceClass::Network);
        control
            .push_match_key(HwMatchKey::compatible(WLANCHAN_NODE_COMPATIBLE).expect("key"))
            .expect("room");
        control
            .push_resource(HwResource::endpoint(0xABCE))
            .expect("room");
        radio.set_settled(false);
        let coming_up = encode(1, &[root, radio, frames, control]);
        radio.set_settled(true);
        let settled = encode(2, &[root, radio, frames, control]);
        let mut tree = ScriptedTree::new(vec![coming_up, settled]);
        let mut store = ScriptedStore::new(Vec::new());
        let mut netstack = CountsBinds::default();
        let mut wland = CountsDevices::default();
        let sink = RecordingSink::new();
        let mut reply_buf = vec![0u8; 64 * 1024];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut wland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("both reactions run");
        assert_eq!(*netstack.binds.borrow(), vec![4]);
        let mut first_radio = [0u8; tairix_abi::net_ipc::IF_NAME_LEN];
        first_radio[..5].copy_from_slice(b"wlan0");
        assert_eq!(wland.binds, vec![(5, first_radio)]);
    }

    /// Reads no configuration at first, then one naming the radio `home`.
    struct RenamesTheRadio {
        loads: u32,
    }

    impl NetworkInterfaceConfigSource for RenamesTheRadio {
        fn load(&mut self) -> Option<tairix_netconfig::InterfaceConfigPlan> {
            self.loads += 1;
            let config =
                tairix_netconfig::NetworkConfig::parse("home.match.mac 02:00:00:00:00:01\n")
                    .expect("parses");
            (self.loads > 1).then(|| tairix_netconfig::InterfaceConfigPlan::of(&config))
        }
    }

    /// A configuration renaming a radio moves no channel, yet the wireless
    /// service must hear of the radio under the name the stack now gives it.
    #[test]
    fn a_radio_renamed_by_its_configuration_is_handed_over_again() {
        let mut tree = FixedSnapshotTree {
            snapshot: settled_radio(),
            reads: 0,
            woken: vec![Woken::Mounts],
        };
        let mut store = ScriptedStore::new(Vec::new());
        let mut netstack = CountsBinds::default();
        let mut wland = CountsDevices::default();
        let sink = RecordingSink::new();
        let mut reply_buf = vec![0u8; 64 * 1024];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut wland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut RenamesTheRadio { loads: 0 },
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("both reactions run");
        let name = |text: &[u8]| {
            let mut name = [0u8; tairix_abi::net_ipc::IF_NAME_LEN];
            name[..text.len()].copy_from_slice(text);
            name
        };
        assert_eq!(wland.binds, vec![(5, name(b"wlan0")), (5, name(b"home"))]);
    }

    /// A hardware tree enumerated once at boot that never changes again —
    /// what QEMU `virt` and a fixed board present, having no hotplug.
    ///
    /// Unlike [`ScriptedTree`] this models the kernel's parking semantics
    /// instead of handing out a scripted sequence of changes: a wait under a
    /// finite deadline elapses with [`Errno::TimedOut`], and an *unbounded*
    /// wait on a generation that can never advance is a park for the rest of
    /// the boot, reported as [`Errno::WouldBlock`] so a host test observes
    /// the hang a guest would suffer instead of being handed a reaction the
    /// kernel would never deliver.
    struct StaticTree {
        snapshot: Vec<u8>,
    }

    quiet_presence!(StaticTree);

    impl StaticTree {
        fn new(snapshot: Vec<u8>) -> Self {
            Self { snapshot }
        }
    }

    impl HwTreeService for StaticTree {
        fn read_tree(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
            if buf.len() < self.snapshot.len() {
                return Err(Errno::BufferTooSmall);
            }
            buf[..self.snapshot.len()].copy_from_slice(&self.snapshot);
            Ok(self.snapshot.len())
        }

        fn wait_for_change(&mut self, timeout_ns: u64) -> Result<Woken, Errno> {
            if timeout_ns == tairix_abi::NO_TIMEOUT_NS {
                return Err(Errno::WouldBlock);
            }
            Err(Errno::TimedOut)
        }

        fn has_moved(&mut self) -> bool {
            false
        }

        fn on_header(&mut self, _header: &HwTreeHeader) {}

        fn on_node(&mut self, _node: &HwNode) {}
    }

    /// A store whose endpoint is unbound for its first `refusals` catalogue
    /// fetches — the system volume not yet up — and which serves a real
    /// catalogue and load replies after that.
    struct DeferredCatalogue {
        refusals: u32,
        catalogue: Vec<(u32, Vec<DriverBindKey>)>,
        loads: RefCell<Vec<(u32, u32)>>,
    }

    impl DriverStoreCall for DeferredCatalogue {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            match StoreRequest::decode(request)? {
                StoreRequest::Catalogue if self.refusals > 0 => {
                    self.refusals -= 1;
                    // An unbound endpoint refuses the call itself; there is
                    // no in-band reply to frame.
                    Err(Errno::NotFound)
                }
                StoreRequest::Catalogue => frame_catalogue(reply, &self.catalogue),
                StoreRequest::Load { bundle_id, node_id } => {
                    self.loads.borrow_mut().push((bundle_id, node_id));
                    let seq = self.loads.borrow().len() as u64;
                    encode_load_reply(reply, 0x1000 + seq)
                }
                StoreRequest::Unload { .. } => Err(Errno::NotFound),
                StoreRequest::ReadConfig { .. } => {
                    tairix_abi::driver_store::encode_error_reply(reply, Errno::NotFound)
                }
            }
        }
    }

    /// The catalogue fetch is retried on the loop's own deadline, so a tree
    /// that never changes still autoloads once the store appears.
    ///
    /// The store endpoint binds after the boot floor has the system volume
    /// up, and nothing bumps the hardware-tree generation when it does. A
    /// device tree with no hotplug therefore never advances its generation
    /// again, so an indefinite wait here parked the device manager for the
    /// life of the boot with no catalogue and autoloaded nothing.
    #[test]
    fn a_deferred_catalogue_is_retried_on_a_tree_that_never_changes() {
        let kbd = HwMatchKey::virtio(0x1234);
        let mut tree = StaticTree::new(encode(
            1,
            &[
                HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
                input_node(2, kbd),
            ],
        ));
        let mut store = DeferredCatalogue {
            refusals: 1,
            catalogue: vec![(7, vec![bind(5, kbd)])],
            loads: RefCell::new(Vec::new()),
        };
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(1),
        )
        .expect("the loop retries the fetch rather than parking for ever");

        assert_eq!(
            store.loads.borrow().as_slice(),
            &[(7, 2)],
            "the node matched on the retry once the store answered"
        );
        assert!(
            sink.ids().contains(&events::DRIVER_STORE_UNAVAILABLE.0),
            "the first fetch was refused: {:?}",
            sink.ids()
        );
        assert!(
            sink.ids().contains(&events::NODE_BOUND.0),
            "{:?}",
            sink.ids()
        );
    }

    /// A catalogue that comes once the devices are known is loaded from to its end, though
    /// a pass breaks off for a tree that then holds just what it did.
    #[test]
    fn a_late_catalogue_is_loaded_from_to_its_end() {
        let [bus, other] = [0xB0, 0x0757].map(HwMatchKey::virtio);
        let node = |id, class, key| {
            let mut node = HwNode::new(id, 1, class);
            node.push_match_key(key).expect("key fits");
            node.set_settled(true);
            node.set_driven(true);
            node
        };
        let nodes = [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            node(2, HwDeviceClass::Display, other),
            node(3, HwDeviceClass::Bus, bus),
        ];
        let mut tree = ScriptedTree::new((1..=3).map(|read| encode(read, &nodes)).collect());
        tree.moves = 1;
        let mut store = DeferredCatalogue {
            refusals: 1,
            catalogue: vec![(7, vec![bind(5, bus)]), (8, vec![bind(5, other)])],
            loads: RefCell::new(Vec::new()),
        };
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &RecordingSink::new(),
            &mut [0u8; 4096],
            Some(1),
        )
        .expect("the tree is read each time");
        assert_eq!(store.loads.borrow().as_slice(), &[(7, 3), (8, 2)]);
        assert_eq!((tree.moves, tree.next), (0, 3), "broken off once");
    }

    /// A driver of a [`StoreBeingRead`], with whether its folder is one of those read
    /// first.
    type FoundDriver = (u32, bool, DriverBindKey);

    /// A store still being read, answering each fetch with the drivers it has found by
    /// then and whether they are all of them.
    struct StoreBeingRead {
        read: Vec<(Vec<FoundDriver>, bool)>,
        loads: Vec<(u32, u32)>,
    }

    impl DriverStoreCall for StoreBeingRead {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            match StoreRequest::decode(request)? {
                StoreRequest::Catalogue => {
                    let (drivers, whole) = self.read.remove(0);
                    let items: Vec<CatalogueItem<'_>> = drivers
                        .iter()
                        .map(|(bundle_id, first, key)| CatalogueItem {
                            bundle_id: *bundle_id,
                            first: *first,
                            bind_keys: core::slice::from_ref(key),
                        })
                        .collect();
                    encode_catalogue_reply(reply, &items, whole)
                }
                StoreRequest::Load { bundle_id, node_id } => {
                    self.loads.push((bundle_id, node_id));
                    encode_load_reply(reply, 0x1000 + self.loads.len() as u64)
                }
                StoreRequest::Unload { .. } | StoreRequest::ReadConfig { .. } => {
                    Err(Errno::NotFound)
                }
            }
        }
    }

    /// What a boot goes on from is driven while the store is still being read, the rest
    /// once it has been, and only then has the hardware settled; a store read whole is
    /// asked no more.
    #[test]
    fn a_store_still_being_read_is_asked_again_until_it_has_been() {
        let [bus, other] = [0xB0, 0x0757].map(HwMatchKey::virtio);
        let node = |id, class, key| {
            let mut node = HwNode::new(id, 1, class);
            node.push_match_key(key).expect("key fits");
            node.set_settled(true);
            node.set_driven(true);
            node
        };
        let nodes = [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            node(2, HwDeviceClass::Display, other),
            node(3, HwDeviceClass::Bus, bus),
        ];
        let mut tree = ScriptedTree::new((1..=4).map(|read| encode(read, &nodes)).collect());
        let bus_driver = (7, true, bind(EXACT_BIND_PRIORITY, bus));
        let other_driver = (8, false, bind(EXACT_BIND_PRIORITY, other));
        let mut store = StoreBeingRead {
            read: vec![
                (vec![bus_driver], false),
                (vec![bus_driver, other_driver], false),
                (vec![bus_driver, other_driver], true),
            ],
            loads: Vec::new(),
        };
        let sink = RecordingSink::new();
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut [0u8; 4096],
            Some(3),
        )
        .expect("the store is asked no more than it has answers");
        assert_eq!(store.loads, [(7, 3), (8, 2)]);
        assert_eq!(
            tree.waited_under,
            [DEFERRED_RETRY_NS, DEFERRED_RETRY_NS, u64::MAX]
        );
        assert_eq!(
            sink.ids(),
            [
                events::NODE_UNBOUND.0,
                events::NODE_BOUND.0,
                events::NODE_BOUND.0,
                events::DEVICES_SETTLED.0
            ]
        );
    }

    /// The deadline is bounded only while something is outstanding — the
    /// fetch, then the loaded driver's settling — and once the boot hardware
    /// has settled the loop parks indefinitely, so the steady state takes no
    /// wakes.
    #[test]
    fn the_wait_is_bounded_only_while_the_catalogue_or_a_settling_is_outstanding() {
        let kbd = HwMatchKey::virtio(0x1234);
        let node = input_node(2, kbd);
        let mut settled = node;
        settled.set_settled(true);
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let mut tree = ScriptedTree::new(vec![
            encode(1, &[root, node]),
            encode(2, &[root, node]),
            encode(3, &[root, settled]),
            encode(4, &[root, settled]),
        ]);
        let mut store = DeferredCatalogue {
            refusals: 1,
            catalogue: vec![(7, vec![bind(5, kbd)])],
            loads: RefCell::new(Vec::new()),
        };
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut NoNetstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(3),
        )
        .expect("every cycle runs");

        assert_eq!(
            tree.waited_under.as_slice(),
            &[DEFERRED_RETRY_NS, crate::SETTLE_BUDGET_NS, u64::MAX],
            "bounded while the fetch, then the settling, was outstanding; indefinite afterwards"
        );
        assert_eq!(
            tree.settled, 1,
            "readiness is announced once, when it settled"
        );
    }

    /// A network stack that refuses the first hand-off and accepts the rest,
    /// standing in for a stack whose endpoint is not claimed yet.
    struct RefusesFirstBind {
        refusals: u32,
    }

    impl NetstackBind for RefusesFirstBind {
        fn unbind_driver(&mut self, _channel: u32) -> Result<(), Errno> {
            Ok(())
        }

        fn bind_driver(
            &mut self,
            _endpoint_id: u64,
            iface: &[u8; tairix_abi::net_ipc::IF_NAME_LEN],
            _node_location: u64,
            _channel: u32,
        ) -> Result<tairix_abi::net_ipc::BoundDriver, Errno> {
            if self.refusals > 0 {
                self.refusals -= 1;
                return Err(Errno::NotFound);
            }
            Ok(tairix_abi::net_ipc::BoundDriver {
                mac: [2, 0, 0, 0, 0, 1],
                iface: *iface,
            })
        }

        fn apply_settings(
            &mut self,
            _settings: tairix_abi::net_ipc::NetworkSettings,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_interface_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetInterfaceConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }

        fn apply_bond_config(
            &mut self,
            _config: &tairix_abi::net_ipc::NetBondConfigMsg,
        ) -> Result<(), Errno> {
            Ok(())
        }
    }

    /// A channel the stack was not up to accept keeps the deadline bounded so
    /// the hand-off is retried, and the loop parks indefinitely once it binds.
    ///
    /// The regression: the stack claiming its endpoint bumps no generation, so
    /// a loop that bounded its wait only for the catalogue parked forever with
    /// the channel still unbound, leaving a discovered NIC attached to nothing
    /// for the life of the boot.
    #[test]
    fn an_unbound_device_channel_keeps_the_wait_bounded_until_it_binds() {
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let [nic, chan] = settled_nic(3, 2, 0xABCD);
        let mut tree = ScriptedTree::new(vec![
            encode(1, &[root, nic, chan]),
            encode(2, &[root, nic, chan]),
            encode(3, &[root, nic, chan]),
        ]);
        // The catalogue is in hand from the first fetch, so it is never the
        // reason the wait is bounded.
        let mut store = DeferredCatalogue {
            refusals: 0,
            catalogue: Vec::new(),
            loads: RefCell::new(Vec::new()),
        };
        let mut netstack = RefusesFirstBind { refusals: 1 };
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];

        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(2),
        )
        .expect("both cycles run");

        assert_eq!(
            tree.waited_under.as_slice(),
            &[DEFERRED_RETRY_NS, u64::MAX],
            "bounded while the channel was unbound, indefinite once it bound"
        );
    }

    /// A tree that never moves: every bounded wait times out, and an unbounded
    /// one would park forever.
    struct StillTree {
        snapshot: Vec<u8>,
        waited_under: Vec<u64>,
    }

    quiet_presence!(StillTree);

    impl HwTreeService for StillTree {
        fn read_tree(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
            let into = buf
                .get_mut(..self.snapshot.len())
                .ok_or(Errno::BufferTooSmall)?;
            into.copy_from_slice(&self.snapshot);
            Ok(self.snapshot.len())
        }

        fn wait_for_change(&mut self, timeout_ns: u64) -> Result<Woken, Errno> {
            self.waited_under.push(timeout_ns);
            if timeout_ns == u64::MAX {
                return Err(Errno::WouldBlock);
            }
            Err(Errno::TimedOut)
        }

        fn has_moved(&mut self) -> bool {
            false
        }

        fn on_header(&mut self, _header: &HwTreeHeader) {}

        fn on_node(&mut self, _node: &HwNode) {}
    }

    /// Regression: a hand-off the stack kept refusing was retried, and warned
    /// of, every quarter second for the life of the boot.
    #[test]
    fn a_hand_off_that_keeps_failing_is_retried_ever_less_often() {
        let root = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root);
        let [nic, chan] = settled_nic(3, 2, 0xABCD);
        let mut tree = StillTree {
            snapshot: encode(1, &[root, nic, chan]),
            waited_under: Vec::new(),
        };
        let mut store = DeferredCatalogue {
            refusals: 0,
            catalogue: Vec::new(),
            loads: RefCell::new(Vec::new()),
        };
        let mut netstack = RefusesFirstBind { refusals: u32::MAX };
        let sink = RecordingSink::new();
        let mut reply_buf = [0u8; 4096];
        run(
            &mut tree,
            &mut store,
            Seams {
                netstack: &mut netstack,
                wland: &mut NoWland,
                audiod: &mut NoAudiod,
                audiocfg: &mut NoAudioBaseline,
                netcfg: &mut NoConfig,
                netifcfg: &mut NoIfConfig,
                peers: &mut SamePeers,
            },
            &sink,
            &mut reply_buf,
            Some(10),
        )
        .expect("every cycle runs");
        let waits = &tree.waited_under;
        let doubling: Vec<u64> = (0..5).map(|step| DEFERRED_RETRY_NS << step).collect();
        assert_eq!(waits[..5], doubling[..], "{waits:?}");
        assert!(
            waits[5..].iter().all(|wait| *wait > DEFERRED_RETRY_NS << 4),
            "never back to the quarter second while nothing moves: {waits:?}"
        );
    }

    /// Configuration on the root volume is read once that volume is mounted,
    /// which moves the mount table and no hardware-tree node (D246).
    #[test]
    fn the_wait_wakes_on_the_mount_table_and_the_services_as_well_as_the_tree() {
        let wakes = |kind, id| {
            WAKE_SOURCES
                .iter()
                .find(|source| source.kind == kind && source.id == id)
                .map(|source| source.woken)
        };
        assert_eq!(wakes(WaitSourceKind::HardwareTree, 0), Some(Woken::Tree));
        assert_eq!(
            wakes(
                WaitSourceKind::SystemNotice,
                u64::from(NoticeTopic::Mounts.as_u32())
            ),
            Some(Woken::Mounts)
        );
        assert_eq!(
            wakes(
                WaitSourceKind::SystemNotice,
                u64::from(NoticeTopic::Services.as_u32())
            ),
            Some(Woken::Services)
        );
    }
}
