//! The DMA translation topology a device tree describes (`plans/IOMMU.md`
//! IOM14), past what the shared walk records on each node: the isolation
//! group of every platform master behind a unit, the firmware windows its
//! reserved-memory regions keep, and how each generic PCI host's requester
//! ids reach units, which the shared PCI probe reads as a [`UnitTopology`].

use alloc::vec::Vec;

use tairix_abi::{
    DmaCoherence, HwNode, HwProperty, HwResource, HwResourceKind, IommuGroup, IommuReservedWindow,
    IommuStreams, ReservedAccess, HW_NODE_MAX_RESOURCES,
};
use tairix_arch_api::fdtwalk::{emitted, provider, reach_grants, Provider};
use tairix_arch_api::HwNodeSink;
use tairix_fdt::iommu::{each_iommu_address, iommu_cells};
use tairix_fdt::pci::each_pci_host;
use tairix_fdt::{DmaReach, Fdt, IdMap, IdMapEntry, Node};
use tairix_log::{Event, Field, FieldValue, Level, Sink};
use tairix_pci::topology::Topology;

use crate::boot_hwtree::CollectingHwNodeSink;
use crate::hwdiscovery::virtio_mmio_slot_base;
use crate::pci_probe::{log_discovery, Unconfined, UnitTopology};

/// How one host's requester ids reach units.
struct HostMap {
    segment: u16,
    mask: u32,
    /// Each entry with its target resolved; [`None`] for a map naming a
    /// target no stream can be read from, or one that does not decode.
    entries: Option<Vec<Entry>>,
}

/// One map entry, its target resolved.
#[derive(Copy, Clone)]
struct Entry {
    map: IdMapEntry,
    /// The unit node translating the ids; [`None`] for a unit translating
    /// nothing it names (one no consumer may use, or one whose specifiers
    /// carry no stream id), whose ids are untranslated.
    unit: Option<u32>,
}

/// Where a map entry sends an id it maps.
#[derive(Copy, Clone)]
enum Mapped {
    /// Through no unit: the id is untranslated.
    Untranslated,
    /// To this stream on the unit with this node id.
    Stream(u32, u32),
}

impl Entry {
    /// Where the entry sends `id`; [`None`] for an id it does not map.
    fn map(&self, id: u32) -> Option<Mapped> {
        let stream = self.map.map(id)?;
        Some(
            self.unit
                .map_or(Mapped::Untranslated, |unit| Mapped::Stream(unit, stream)),
        )
    }
}

/// Why a host's map names no unit for its ids.
enum Unresolved {
    /// It does not decode, or names a target that is no unit.
    Undescribed,
    /// Its entries could not be held.
    Exhausted,
}

/// Who masters DMA as a range of streams.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Owner {
    /// The functions of a PCI segment.
    Host(u16),
    /// A platform master, by its node's position among the collected ones.
    Platform(usize),
}

/// Streams `[first, last]` on unit node `unit`, mastered by `owner`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Claim {
    unit: u32,
    first: u32,
    last: u32,
    owner: Owner,
}

/// The translation topology a device tree describes.
pub struct FdtUnits {
    hosts: Vec<HostMap>,
    /// Every stream range any owner masters DMA as, by unit then first
    /// stream.
    claims: Vec<Claim>,
    /// For each claim, the highest stream it or any claim before it on its
    /// unit reaches: a backward scan for a stream stops below it.
    reach: Vec<u32>,
    /// The topology could not be recorded, so no segment's translation can
    /// be described.
    unrecorded: bool,
}

impl FdtUnits {
    /// Read the topology `fdt` describes and complete the platform masters
    /// the walk collected into `sink`: each joins one isolation group with
    /// every master it shares a stream with, named by their least stream,
    /// and its unit keeps the firmware windows its reserved-memory regions
    /// ask for. A master is confined by no group — and the refusal audited —
    /// whose group spans units, shares a stream with a host's devices, or
    /// asks for a window its domain cannot keep. Where the topology cannot be
    /// held, every master stays ungrouped and every segment a host maps is
    /// left undescribed.
    pub fn read(fdt: &Fdt<'_>, sink: &mut CollectingHwNodeSink, log: &dyn Sink) -> Self {
        state_integrated_streams(sink.nodes_mut(), log);
        record_fault_interrupts(fdt, sink.nodes_mut(), log);
        place_function_units(fdt, sink.nodes_mut(), log);
        log_undescribed_masters(fdt, sink.nodes(), log);
        Self::record(fdt, sink, log).unwrap_or_else(|| {
            log_discovery(
                log,
                Level::Error,
                "dma translation topology unrecorded; nothing behind a unit confined",
            );
            Self {
                hosts: Vec::new(),
                claims: Vec::new(),
                reach: Vec::new(),
                unrecorded: true,
            }
        })
    }

    fn record(fdt: &Fdt<'_>, sink: &mut CollectingHwNodeSink, log: &dyn Sink) -> Option<Self> {
        let hosts = host_maps(fdt)?;
        let masters = platform_masters(sink.nodes())?;
        let mut claims = Vec::new();
        for host in &hosts {
            for entry in host.entries.iter().flatten() {
                let (Some(unit), Some(targets)) = (entry.unit, entry.map.targets()) else {
                    continue;
                };
                claims.try_reserve(1).ok()?;
                claims.push(Claim {
                    unit,
                    first: *targets.start(),
                    last: *targets.end(),
                    owner: Owner::Host(host.segment),
                });
            }
        }
        for (at, &index) in masters.iter().enumerate() {
            for range in streams_of(&sink.nodes()[index]) {
                claims.try_reserve(1).ok()?;
                claims.push(Claim {
                    unit: range.unit(),
                    first: range.first(),
                    last: range.first() + (range.count() - 1),
                    owner: Owner::Platform(at),
                });
            }
        }
        claims.sort_unstable();
        let mut reach = Vec::new();
        reach.try_reserve_exact(claims.len()).ok()?;
        for (at, claim) in claims.iter().enumerate() {
            let before = at
                .checked_sub(1)
                .filter(|&before| claims[before].unit == claim.unit)
                .map_or(claim.last, |before| reach[before]);
            reach.push(before.max(claim.last));
        }
        let mut groups = Groups::of(&claims, masters.len())?;
        groups.keep_windows(fdt, sink, &masters)?;
        groups.apply(sink, &masters, log);
        Some(Self {
            hosts,
            claims,
            reach,
            unrecorded: false,
        })
    }

    fn host(&self, segment: u16) -> Option<&HostMap> {
        self.hosts.iter().find(|host| host.segment == segment)
    }
}

impl UnitTopology for FdtUnits {
    fn covers(&self, segment: u16) -> bool {
        self.unrecorded || self.host(segment).is_some()
    }

    /// The units are the walk's own nodes, already collected.
    fn emit(
        &mut self,
        _walks: &[(u16, &Topology)],
        _sink: &mut dyn HwNodeSink,
        _log: &dyn Sink,
    ) -> Result<(), Unconfined> {
        Ok(())
    }

    fn strands(&self, segment: u16) -> bool {
        self.unrecorded
            || self
                .host(segment)
                .is_some_and(|host| host.entries.is_none())
    }

    fn stream(&self, segment: u16, _walk: &Topology, requester: u16) -> Option<(u32, u32)> {
        let host = self.host(segment)?;
        let id = u32::from(requester) & host.mask;
        match host
            .entries
            .as_ref()?
            .iter()
            .find_map(|entry| entry.map(id))?
        {
            Mapped::Stream(unit, stream) => Some((unit, stream)),
            Mapped::Untranslated => None,
        }
    }

    fn firmware_alias(&self, _segment: u16, _requester: u16) -> Option<u16> {
        None
    }

    fn contested(&self, segment: u16, unit: u32, stream: u32) -> bool {
        let first = self.claims.partition_point(|claim| claim.unit < unit);
        let end = first
            + self.claims[first..]
                .partition_point(|claim| claim.unit == unit && claim.first <= stream);
        self.claims[first..end]
            .iter()
            .zip(&self.reach[first..end])
            .rev()
            .take_while(|&(_, &reach)| reach >= stream)
            .any(|(claim, _)| claim.last >= stream && claim.owner != Owner::Host(segment))
    }
}

/// Every operational host's map. A segment two hosts name is no one's: which
/// one the PCI bring-up reached could not be told, so its map is undescribed
/// whatever either says, and the segment is stranded.
fn host_maps(fdt: &Fdt<'_>) -> Option<Vec<HostMap>> {
    let mut hosts: Vec<HostMap> = Vec::new();
    let mut seen: Vec<u16> = Vec::new();
    let mut held = true;
    each_pci_host(fdt, |host| {
        if !held {
            return;
        }
        if seen.contains(&host.segment) {
            if let Some(known) = hosts.iter_mut().find(|known| known.segment == host.segment) {
                known.entries = None;
            } else {
                held = hosts.try_reserve(1).is_ok();
                if held {
                    hosts.push(HostMap {
                        segment: host.segment,
                        mask: u32::MAX,
                        entries: None,
                    });
                }
            }
            return;
        }
        held = seen.try_reserve(1).is_ok();
        if !held {
            return;
        }
        seen.push(host.segment);
        let (mask, resolved) = match host.iommu_map() {
            Ok(None) => return,
            Ok(Some(map)) => (map.mask(), resolve(fdt, &map)),
            Err(_) => (u32::MAX, Err(Unresolved::Undescribed)),
        };
        let entries = match resolved {
            Ok(entries) => Some(entries),
            Err(Unresolved::Undescribed) => None,
            Err(Unresolved::Exhausted) => {
                held = false;
                return;
            }
        };
        held = hosts.try_reserve(1).is_ok();
        if held {
            hosts.push(HostMap {
                segment: host.segment,
                mask,
                entries,
            });
        }
    });
    held.then_some(hosts)
}

/// `map`'s entries with each target resolved to the unit the walk numbered.
fn resolve(fdt: &Fdt<'_>, map: &IdMap<'_>) -> Result<Vec<Entry>, Unresolved> {
    let mut entries = Vec::new();
    for entry in map.entries() {
        // A map's specifier is one cell: a target taking any other number is
        // no unit the map can name.
        let unit = match provider(fdt, entry.target) {
            Some(Provider::Emitted(id, node)) if iommu_cells(&node) == Some(1) => Some(id),
            Some(Provider::Unusable(node)) if iommu_cells(&node).is_some() => None,
            _ => return Err(Unresolved::Undescribed),
        };
        entries.try_reserve(1).map_err(|_| Unresolved::Exhausted)?;
        entries.push(Entry { map: entry, unit });
    }
    Ok(entries)
}

/// The positions in `nodes` of the platform masters the walk collected: the
/// nodes naming streams and no group yet.
fn platform_masters(nodes: &[HwNode]) -> Option<Vec<usize>> {
    let mut masters = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let resources = node.resources();
        let streams = resources
            .iter()
            .any(|r| r.kind() == Some(HwResourceKind::IommuStream));
        let grouped = resources
            .iter()
            .any(|r| r.kind() == Some(HwResourceKind::IommuGroup));
        if streams && !grouped {
            masters.try_reserve(1).ok()?;
            masters.push(index);
        }
    }
    Some(masters)
}

fn streams_of(node: &HwNode) -> impl Iterator<Item = IommuStreams> + '_ {
    node.resources()
        .iter()
        .filter_map(|r| r.iommu_streams().ok())
}

/// Why a platform master's group confines nothing.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Refusal {
    /// It shares a stream with a host's devices, or masters through two units.
    Unconfinable,
    /// Firmware asks its domain for a window it cannot keep.
    UnkeptWindow,
}

impl Refusal {
    fn reason(self) -> &'static str {
        match self {
            Self::Unconfinable => "unconfinable",
            Self::UnkeptWindow => "unkept_window",
        }
    }
}

/// The platform masters' isolation groups: a union of the masters sharing a
/// stream, by their position among the masters.
struct Groups {
    parent: Vec<usize>,
    /// By root: the unit the group masters through, its least stream, why it
    /// confines nothing, and the firmware windows its unit keeps for it.
    unit: Vec<Option<u32>>,
    least: Vec<u32>,
    refusal: Vec<Option<Refusal>>,
    windows: Vec<Vec<IommuReservedWindow>>,
}

impl Groups {
    /// Join the masters `claims` names wherever their streams meet on a unit,
    /// sweeping each unit's claims in order of first stream: a run of claims
    /// each reaching into the one before is one group. A run holding a
    /// host's claim leaves every master in it unconfinable.
    fn of(claims: &[Claim], masters: usize) -> Option<Self> {
        let mut groups = Self {
            parent: Vec::new(),
            unit: Vec::new(),
            least: Vec::new(),
            refusal: Vec::new(),
            windows: Vec::new(),
        };
        groups.parent.try_reserve_exact(masters).ok()?;
        groups.unit.try_reserve_exact(masters).ok()?;
        groups.least.try_reserve_exact(masters).ok()?;
        groups.refusal.try_reserve_exact(masters).ok()?;
        groups.windows.try_reserve_exact(masters).ok()?;
        groups.parent.extend(0..masters);
        groups.unit.resize(masters, None);
        groups.least.resize(masters, u32::MAX);
        groups.refusal.resize(masters, None);
        groups.windows.resize_with(masters, Vec::new);
        let mut start = 0;
        while start < claims.len() {
            let unit = claims[start].unit;
            let mut last = claims[start].last;
            let mut end = start + 1;
            while end < claims.len() && claims[end].unit == unit && claims[end].first <= last {
                last = last.max(claims[end].last);
                end += 1;
            }
            groups.join(&claims[start..end]);
            start = end;
        }
        for claim in claims {
            let Owner::Platform(at) = claim.owner else {
                continue;
            };
            let root = groups.root(at);
            groups.least[root] = groups.least[root].min(claim.first);
            match groups.unit[root] {
                None => groups.unit[root] = Some(claim.unit),
                Some(unit) if unit != claim.unit => groups.refuse(root, Refusal::Unconfinable),
                Some(_) => {}
            }
        }
        Some(groups)
    }

    fn root(&mut self, mut at: usize) -> usize {
        while self.parent[at] != at {
            self.parent[at] = self.parent[self.parent[at]];
            at = self.parent[at];
        }
        at
    }

    /// Join every master of `run`, claims that meet on one unit.
    fn join(&mut self, run: &[Claim]) {
        let mut joined = None;
        let mut hosted = false;
        for claim in run {
            match claim.owner {
                Owner::Host(_) => hosted = true,
                Owner::Platform(at) => {
                    let root = self.root(at);
                    let into = *joined.get_or_insert(root);
                    if root != into {
                        self.parent[root] = into;
                        let refusal = self.refusal[root];
                        if let Some(refusal) = refusal {
                            self.refuse(into, refusal);
                        }
                    }
                }
            }
        }
        if let (true, Some(root)) = (hosted, joined) {
            self.refuse(root, Refusal::Unconfinable);
        }
    }

    fn refuse(&mut self, root: usize, refusal: Refusal) {
        self.refusal[root].get_or_insert(refusal);
    }

    /// Gather the firmware windows each master's reserved-memory regions ask
    /// its domain to keep, on every stream it masters as: a group asking for
    /// one its domain cannot keep — mapping memory elsewhere than at its own
    /// address, keeping an I/O range out of use, not whole pages, or past
    /// what its unit's node holds — confines nothing.
    fn keep_windows(
        &mut self,
        fdt: &Fdt<'_>,
        sink: &CollectingHwNodeSink,
        masters: &[usize],
    ) -> Option<()> {
        if masters.is_empty() {
            return Some(());
        }
        let mut by_id = Vec::new();
        by_id.try_reserve_exact(masters.len()).ok()?;
        by_id.extend(
            masters
                .iter()
                .enumerate()
                .map(|(at, &index)| (sink.nodes()[index].id(), at)),
        );
        by_id.sort_unstable();
        for (id, node, _) in emitted(fdt) {
            let Ok(found) = by_id.binary_search_by_key(&id, |&(id, _)| id) else {
                continue;
            };
            let at = by_id[found].1;
            let root = self.root(at);
            let mut asked = Ok(());
            let mut windows = Vec::new();
            let read = each_iommu_address(fdt, &node, &mut |window| {
                if asked.is_err() {
                    return;
                }
                // A device tree names no access for a window: the device
                // reads and writes it.
                let kept = window
                    .is_identity()
                    .then(|| {
                        IommuReservedWindow::new(
                            0,
                            window.iova,
                            window.len,
                            ReservedAccess::ReadWrite,
                        )
                        .ok()
                    })
                    .flatten();
                match kept {
                    Some(_) if windows.try_reserve(1).is_ok() => windows.push(window),
                    Some(_) => asked = Err(None),
                    None => asked = Err(Some(Refusal::UnkeptWindow)),
                }
            });
            match (read, asked) {
                (Err(_), _) | (_, Err(Some(_))) => self.refuse(root, Refusal::UnkeptWindow),
                (_, Err(None)) => return None,
                (Ok(()), Ok(())) => {
                    for window in windows {
                        for range in streams_of(&sink.nodes()[masters[at]]) {
                            for stream in range.first()..=range.first() + (range.count() - 1) {
                                let kept = IommuReservedWindow::new(
                                    stream,
                                    window.iova,
                                    window.len,
                                    ReservedAccess::ReadWrite,
                                )
                                .ok()?;
                                self.windows[root].try_reserve(1).ok()?;
                                self.windows[root].push(kept);
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    /// Record every group on the collected nodes: each confining group's
    /// windows on its unit, all of them or — past what the unit's node holds
    /// — none and the group refused, then its members' group; each refused
    /// group audited, member by member.
    fn apply(&mut self, sink: &mut CollectingHwNodeSink, masters: &[usize], log: &dyn Sink) {
        for root in 0..masters.len() {
            if self.root(root) != root || self.refusal[root].is_some() {
                continue;
            }
            let Some(unit) = self.unit[root] else {
                continue;
            };
            let Some(node) = sink.nodes_mut().iter_mut().find(|node| node.id() == unit) else {
                self.refuse(root, Refusal::UnkeptWindow);
                continue;
            };
            let windows = &self.windows[root];
            if HW_NODE_MAX_RESOURCES - node.resources().len() < windows.len() {
                self.refuse(root, Refusal::UnkeptWindow);
                continue;
            }
            for &window in windows {
                let _ = node.push_resource(HwResource::iommu_reserved_window(window));
            }
        }
        for (at, &index) in masters.iter().enumerate() {
            let root = self.root(at);
            let node = &mut sink.nodes_mut()[index];
            let refusal = match (self.refusal[root], self.unit[root]) {
                (None, Some(unit)) => {
                    let group = IommuGroup::new(unit, self.least[root]);
                    match node.push_resource(HwResource::iommu_group_member(group)) {
                        Ok(()) => continue,
                        Err(_) => Refusal::Unconfinable,
                    }
                }
                (refusal, _) => refusal.unwrap_or(Refusal::Unconfinable),
            };
            log_refused(
                log,
                node.id(),
                self.unit[root].unwrap_or(u32::MAX),
                refusal.reason(),
            );
        }
    }
}

/// Where among `nodes` the walk's node `id` is. The walk collects its nodes
/// first, numbered from the root at zero, so that is where to look first.
fn walked(nodes: &[HwNode], id: u32) -> Option<usize> {
    usize::try_from(id)
        .ok()
        .filter(|&at| nodes.get(at).is_some_and(|entry| entry.id() == id))
        .or_else(|| nodes.iter().position(|entry| entry.id() == id))
}

/// State the one stream of each master a unit inside it translates, so it
/// joins a group of its own as any master does; one whose node has no room
/// for it names none, and is refused a driver.
fn state_integrated_streams(nodes: &mut [HwNode], log: &dyn Sink) {
    for node in nodes {
        let Some(streams) = tairix_kernel_core::iommu::integrated_stream(node) else {
            continue;
        };
        if node
            .push_resource(HwResource::iommu_stream(streams))
            .is_err()
        {
            log_discovery(
                log,
                Level::Error,
                "an integrated unit's master has no room for its stream; it is refused a driver",
            );
        }
    }
}

/// State on each unit the place of the wired line it raises its faults on:
/// as an `SMMUv3`'s binding names it in `interrupt-names`, and a RISC-V
/// IOMMU's family chooses it.
fn record_fault_interrupts(fdt: &Fdt<'_>, nodes: &mut [HwNode], log: &dyn Sink) {
    for (id, node, _) in emitted(fdt) {
        if node.property("#iommu-cells").is_none() {
            continue;
        }
        let place = if node.is_compatible(tairix_kernel_iommu_smmuv3::COMPATIBLE) {
            node.property("interrupt-names").and_then(|names| {
                tairix_kernel_iommu_smmuv3::fault_interrupt(&names.iter_strings())
            })
        } else if node.is_compatible(tairix_kernel_iommu_riscv::COMPATIBLE) {
            Some(tairix_kernel_iommu_riscv::FAULT_INTERRUPT)
        } else if node.is_compatible(tairix_virtio::transport_mmio::COMPATIBLE) {
            Some(tairix_kernel_iommu_virtio::FAULT_INTERRUPT)
        } else {
            None
        };
        let Some(place) = place else {
            continue;
        };
        if let Some(at) = walked(nodes, id) {
            record_fault_place(&mut nodes[at], place, log);
        }
    }
}

/// State on a unit's node the place of its fault line, saying so where the
/// node has no room: the unit's faults then raise nothing.
fn record_fault_place(node: &mut HwNode, place: u32, log: &dyn Sink) {
    let fact = HwResource::property(HwProperty::FaultInterrupt, u64::from(place));
    if node.push_resource(fact).is_err() {
        log_discovery(
            log,
            Level::Error,
            "a translation unit's fault line unrecorded; its faults raise nothing",
        );
    }
}

/// Give each unit that is a function on a host's root bus — a virtio-iommu —
/// its node address, `(segment << 16) | requester id`, by which the kernel
/// reaches the function, and its faults' place: the first of its
/// interrupts, its INTx pin, which the host's bring-up resolves.
fn place_function_units(fdt: &Fdt<'_>, nodes: &mut [HwNode], log: &dyn Sink) {
    each_pci_host(fdt, |host| {
        host.units(fdt, &mut |requester, unit| {
            let Some(at) = emitted(fdt)
                .find(|(_, node, _)| node.offset() == unit.offset())
                .and_then(|(id, _, _)| walked(nodes, id))
            else {
                return;
            };
            nodes[at].set_address(u32::from(host.segment) << 16 | u32::from(requester));
            record_fault_place(
                &mut nodes[at],
                tairix_kernel_iommu_virtio::FAULT_INTERRUPT,
                log,
            );
        });
    });
}

/// Audit every master whose `iommus` the walk could not describe: it was
/// given no DMA authority at all.
fn log_undescribed_masters(fdt: &Fdt<'_>, nodes: &[HwNode], log: &dyn Sink) {
    for (id, node, _) in emitted(fdt) {
        if !names_units(&node) {
            continue;
        }
        let Some(entry) = walked(nodes, id).map(|at| &nodes[at]) else {
            continue;
        };
        if !described(entry) {
            log_refused(log, id, u32::MAX, "undescribed");
        }
    }
}

fn names_units(node: &Node<'_>) -> bool {
    node.property("iommus")
        .is_some_and(|iommus| !iommus.value().is_empty())
}

/// Whether the walk described the DMA of the master `entry` names, through
/// units or around them.
fn described(entry: &HwNode) -> bool {
    entry.resources().iter().any(|r| {
        matches!(
            r.kind(),
            Some(HwResourceKind::IommuStream | HwResourceKind::Dma)
        )
    })
}

/// One operational virtio-mmio slot, as the walk reads it.
pub struct Slot<'a> {
    id: u32,
    /// Its node.
    pub node: Node<'a>,
    /// Its register base.
    pub base: u64,
    /// Where its device reaches memory by DMA; [`None`] where its buses map
    /// nothing.
    pub reach: Option<DmaReach>,
    /// How that DMA meets the CPU's caches.
    pub coherence: DmaCoherence,
}

/// Every operational virtio-mmio slot of `fdt` whose register base is
/// `wanted`, on an architecture whose masters are `convention` where no node
/// says.
fn slots<'a>(
    fdt: &Fdt<'a>,
    convention: DmaCoherence,
    wanted: impl Fn(u64) -> bool,
) -> impl Iterator<Item = Slot<'a>> {
    let mut walk = emitted(fdt);
    core::iter::from_fn(move || loop {
        let (id, node, stated) = walk.next()?;
        if let Some(base) = virtio_mmio_slot_base(walk.placed()).filter(|&base| wanted(base)) {
            return Some(Slot {
                id,
                node,
                base,
                reach: walk.placed().reach(),
                coherence: stated.unwrap_or(convention),
            });
        }
    })
}

/// The operational slot at `base` in `fdt`, on an architecture whose masters
/// are `convention` where no node says; [`None`] where no one slot is, as two
/// slots naming one register window describe no one device.
#[must_use]
pub fn slot<'a>(fdt: &Fdt<'a>, base: u64, convention: DmaCoherence) -> Option<Slot<'a>> {
    let mut at_base = slots(fdt, convention, |at| at == base);
    let slot = at_base.next()?;
    at_base.next().is_none().then_some(slot)
}

/// What the device the virtio-mmio probe finds in each slot masters DMA as:
/// what the walk read from the slot's own node, so the device is confined
/// exactly as its slot is described.
pub struct SlotDma {
    /// Each translated slot's streams, by its register base.
    streams: Vec<(u64, IommuStreams)>,
    /// The slots whose DMA the walk could not describe; [`None`] when the
    /// slots could not be recorded, which leaves every slot so.
    undescribed: Option<Vec<u64>>,
    /// Each slot's DMA grants, by its register base.
    grants: Vec<(u64, HwResource)>,
}

/// A slot whose DMA the tree cannot describe: its device masters none.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Undescribed;

impl SlotDma {
    /// Read every operational slot of `fdt`, as the walk described it among
    /// `nodes`, on an architecture whose masters are `convention` where no
    /// node says.
    #[must_use]
    pub fn read(fdt: &Fdt<'_>, nodes: &[HwNode], convention: DmaCoherence) -> Self {
        Self::record(fdt, nodes, convention).unwrap_or(Self {
            streams: Vec::new(),
            undescribed: None,
            grants: Vec::new(),
        })
    }

    fn record(fdt: &Fdt<'_>, nodes: &[HwNode], convention: DmaCoherence) -> Option<Self> {
        let mut streams = Vec::new();
        let mut undescribed = Vec::new();
        let mut grants = Vec::new();
        let mut bases = Vec::new();
        for slot in slots(fdt, convention, |_| true) {
            bases.try_reserve(1).ok()?;
            bases.push(slot.base);
            for grant in reach_grants(slot.reach.as_ref(), slot.coherence) {
                grants.try_reserve(1).ok()?;
                grants.push((slot.base, grant));
            }
            if !names_units(&slot.node) {
                continue;
            }
            let entry = walked(nodes, slot.id).map(|at| &nodes[at]);
            let translated = streams.len();
            for range in entry.into_iter().flat_map(streams_of) {
                streams.try_reserve(1).ok()?;
                streams.push((slot.base, range));
            }
            if streams.len() == translated && !entry.is_some_and(described) {
                undescribed.try_reserve(1).ok()?;
                undescribed.push(slot.base);
            }
        }
        // Two slots naming one register window describe no one device.
        bases.sort_unstable();
        let mut doubled = Vec::new();
        for run in bases.chunk_by(|a, b| a == b).filter(|run| run.len() > 1) {
            doubled.try_reserve(1).ok()?;
            doubled.push(run[0]);
        }
        let single = |base: u64| doubled.binary_search(&base).is_err();
        grants.retain(|&(base, _)| single(base));
        undescribed.try_reserve(doubled.len()).ok()?;
        undescribed.extend_from_slice(&doubled);
        Some(Self {
            streams,
            undescribed: Some(undescribed),
            grants,
        })
    }

    /// The DMA grants of the device in the slot at `base`, as its buses reach
    /// memory ([`reach_grants`]): none for a slot the tree does not list, one
    /// whose buses map nothing, or one whose base another slot names too.
    pub fn grants(&self, base: u64) -> impl Iterator<Item = HwResource> + '_ {
        self.grants
            .iter()
            .filter(move |&&(at, _)| at == base)
            .map(|&(_, grant)| grant)
    }

    /// The streams the device in the slot at `base` masters DMA as: none for
    /// one reaching memory around every unit.
    ///
    /// # Errors
    ///
    /// [`Undescribed`] for a slot whose DMA the tree cannot describe.
    pub fn streams(
        &self,
        base: u64,
    ) -> Result<impl Iterator<Item = IommuStreams> + '_, Undescribed> {
        if self
            .undescribed
            .as_ref()
            .is_none_or(|slots| slots.contains(&base))
        {
            return Err(Undescribed);
        }
        Ok(self
            .streams
            .iter()
            .filter(move |&&(at, _)| at == base)
            .map(|&(_, range)| range))
    }
}

#[cfg(test)]
impl SlotDma {
    /// A tree none of whose slots names a unit, the slot at each base of
    /// `grants` granted those grants and every other slot none.
    pub(crate) fn granting(grants: Vec<(u64, HwResource)>) -> Self {
        Self {
            streams: Vec::new(),
            undescribed: Some(Vec::new()),
            grants,
        }
    }

    /// This tree with its slots at `streams`' bases mastering DMA as those
    /// streams, and its slots at `undescribed` undescribed.
    pub(crate) fn naming_units(
        self,
        streams: Vec<(u64, IommuStreams)>,
        undescribed: Vec<u64>,
    ) -> Self {
        Self {
            streams,
            undescribed: Some(undescribed),
            ..self
        }
    }
}

fn log_refused(log: &dyn Sink, node: u32, unit: u32, reason: &'static str) {
    let event = tairix_kernel_core::AuditEvent::DmaTranslationBypass;
    tairix_log::log(
        log,
        &Event {
            level: Level::Warn,
            id: event.id(),
            message: event.message(),
            fields: &[
                Field {
                    key: "node",
                    value: FieldValue::UnsignedInt(u64::from(node)),
                },
                Field {
                    key: "unit",
                    value: FieldValue::UnsignedInt(u64::from(unit)),
                },
                Field {
                    key: "reason",
                    value: FieldValue::Str(reason),
                },
            ],
        },
    );
}

#[cfg(test)]
#[path = "iommu_fdt_tests.rs"]
mod tests;
