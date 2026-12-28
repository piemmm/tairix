//! DMA translation: every unit discovery reported that a family here can
//! drive, and the domain each translated node's owner maps its carves into
//! (`plans/IOMMU.md`).
//!
//! A node is translated when its tree entry names an [`IommuStreams`] on a
//! unit brought up here. Its owner's first carve claims the node's isolation
//! group ([`tairix_abi::IommuGroup`]) and creates a domain translating every stream the
//! node's DMA arrives as, with the firmware windows they keep; each carve maps
//! there; the owner's end revokes it — streams blocked, the unit's caches
//! confirmed clean — after which every carve of that generation is unreachable
//! and is freed at once rather than quarantined. One owner holds a group at a
//! time: the fabric cannot keep its members apart, so a second node's owner is
//! refused until the first has ended. A stream no owner holds keeps only its
//! firmware windows, in a firmware domain of its own.
//!
//! A node's function masters DMA only while an owner holds its domain: bus
//! mastering is granted once the domain is attached and withdrawn before it
//! is destroyed, except for a stream firmware keeps a window for, which
//! firmware masters again (`mastering`).
//!
//! An end the unit cannot confirm proves nothing about what the device can
//! still reach, and nothing later can: the owner stays recorded for good, its
//! carves are never reused, and its group takes no successor. The facility is
//! the custody of translated carves for the same reason — a block reaches it
//! only when its unit could not confirm the device lost it, so it keeps the
//! frames for good.
//!
//! Locks nest owner state → owners → tree, owner state → firmware → unit, and
//! owner state → PCI host; no two owners' states are held at once. Neither
//! facility-wide lock is held across a wait on a unit: an adoption waits under
//! its own owner's state alone, which it holds from before anyone else can
//! reach the owner, so carves for other groups go on meanwhile. A unit drained
//! at its owner's requests nests requested → unit → owners → tree, no owner's
//! state held: the unit hands its records over with its own lock let go,
//! since containing a storm calls back into it.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ops::Range;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::blkio::FaultDomainState;
use tairix_abi::driver::DriverBindKey;
use tairix_abi::sysinfo::{
    DmaFaultSignal, DmaGroupRecord, DmaNodeRecord, DmaOwnerState, DmaTables, DmaUnitFamily,
    DmaUnitRecord, DmaUnitState,
};
use tairix_abi::{
    DmaCoherence, Errno, HwMatchKey, HwNode, HwProperty, HwResourceKind, IommuReservedWindow,
    IommuStreams, RegisterWindow, ReservedAccess, HW_NODE_MAX_RESOURCES,
};
use tairix_arch_api::{DeviceReset, PageTableFrames};
use tairix_collections::{HashMap, SmallVec};
use tairix_devmatch::{DriverCandidate, MatchResolution};
use tairix_hash::BuildFastHash;
use tairix_inline::ArrayVec;
use tairix_kernel_iommu_api::{
    Access, Clock, Domain, FaultBudget, FrameRun, IdentityWindow, IntegratedUnit, IommuError,
    IommuUnit, Signalling, Stage, TableCoherence, Tables, IO_PAGE_SIZE, UNBOUNDED_BUS,
};
use tairix_kernel_mem::{AllocError, Chunks, DeviceTranslation, DmaCustody, DmaError, FrameBlock};
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_sync::SpinLock;

use crate::audit::{emit, AuditEvent};
use crate::devres::dma_constraint;
use crate::hwtree::HwTreeSource;

mod deferred;
mod faults;
mod mastering;
mod remap;

pub use deferred::{Release, BATCH_CARVES, BATCH_WINDOW_NS};

pub use faults::{FaultEnv, FAULT_LIMITS, FAULT_OWNER};
pub use mastering::{BusMastering, MasterChange, MasterOwner, MasterTarget, Mastering, Quiesced};
pub use remap::{InterruptRouting, RemapEntry, RemapError};
pub use tairix_kernel_iommu_api::{InterruptSource, InterruptTarget, Remapped};

/// The generation the kernel's own bootstrap-floor drivers carve as. Every
/// user driver's is later, and none can take a node from the kernel.
pub const KERNEL_OWNER: u64 = 0;

/// The aperture an owner's first domain is made with: all its unit names.
const FIRST_APERTURE: u64 = u64::MAX;

/// A unit its family has taken over, blocked and not yet translating.
pub struct Unit {
    /// Its hardware-tree node.
    pub node: u32,
    /// Its family's driver.
    pub unit: &'static dyn IommuUnit,
    /// The firmware reserved windows it keeps.
    pub reserved: Vec<IommuReservedWindow>,
    /// How it raises its faults.
    pub faults: FaultSignal,
    /// The family driving it.
    pub family: DmaUnitFamily,
    /// What its faults came to since boot.
    pub counts: FaultCounts,
    /// How a unit drained at its owner's requests is drained.
    pub requested: RequestedFaults,
}

/// The clock and budget a unit drained at its owner's requests is drained
/// under.
#[derive(Default)]
pub struct RequestedFaults(SpinLock<Requested>);

#[derive(Default)]
struct Requested {
    /// The clock its budget runs on, once its faults are served.
    clock: Option<&'static dyn Clock>,
    /// Made at its first drain.
    budget: Option<FaultBudget>,
}

/// What a unit's faults came to since boot, for an administrator: counts
/// alone, read and written relaxed.
#[derive(Debug, Default)]
pub struct FaultCounts {
    recorded: AtomicU64,
    dropped: AtomicU64,
    silenced: AtomicU64,
    /// A task drains them: set before it is admitted, cleared whenever their
    /// routing fails or the task stops.
    heard: AtomicBool,
}

impl FaultCounts {
    pub(crate) fn note_heard(&self, heard: bool) {
        self.heard.store(heard, Ordering::Relaxed);
    }

    pub(crate) fn heard(&self) -> bool {
        self.heard.load(Ordering::Relaxed)
    }

    pub(crate) fn note_recorded(&self) {
        self.recorded.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_dropped(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// `faults` the unit refused with no room to record them.
    pub(crate) fn note_lost(&self, faults: u64) {
        self.dropped.fetch_add(faults, Ordering::Relaxed);
    }

    pub(crate) fn note_silenced(&self) {
        self.silenced.fetch_add(1, Ordering::Relaxed);
    }
}

/// How a unit raises its faults.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FaultSignal {
    /// On the wired line its node names.
    Wired(WiredFaults),
    /// As a message the kernel gives it.
    Message,
    /// Nowhere the kernel hears: on a line the platform does not describe,
    /// the unit raising no message. It translates with its faults unrouted.
    Unheard,
    /// Nowhere: a unit whose master's interrupt is its driver's raises none,
    /// and its faults are drained at each of the owner's requests to it.
    Requests,
}

/// The wired line a unit raises its faults on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WiredFaults {
    /// The controller line.
    pub line: u32,
    /// How it signals.
    pub trigger: tairix_kernel_irq::Trigger,
    /// Its place among the node's interrupts.
    pub place: u32,
}

impl WiredFaults {
    /// The line `node` names for its unit's faults: the interrupt at the
    /// place its [`HwProperty::FaultInterrupt`] states. [`None`] where it
    /// names none, or a place it has no line at.
    #[must_use]
    pub fn of(node: &HwNode) -> Option<Self> {
        let place = node
            .resources()
            .iter()
            .find_map(|r| match r.property_value() {
                Ok((HwProperty::FaultInterrupt, place)) => u32::try_from(place).ok(),
                _ => None,
            })?;
        let irq = node
            .resources()
            .iter()
            .find(|r| r.interrupt_position() == Some(place) && !r.is_message())?;
        Some(Self {
            line: u32::try_from(irq.base()).ok()?,
            trigger: if irq.is_edge_triggered() {
                tairix_kernel_irq::Trigger::Edge
            } else {
                tairix_kernel_irq::Trigger::Level
            },
            place,
        })
    }
}

/// The register ranges windows have been made of in taking units over, so
/// that no byte is reached through two whatever a tree or a device states.
#[derive(Default)]
pub struct MappedRegisters(RefCell<Vec<Range<u64>>>);

/// What a family needs to take a unit over.
pub struct UnitEnv<'a> {
    /// Maps a register window uncached for the kernel.
    pub mmio: &'a dyn Fn(u64, usize) -> Option<NonNull<u8>>,
    /// The windows already made.
    pub mapped: &'a MappedRegisters,
    /// Where the unit's tables come from.
    pub frames: &'static dyn PageTableFrames,
    /// Table write-back for a walker that does not snoop, where the port has
    /// one.
    pub coherence: Option<&'static dyn TableCoherence>,
    /// The clock a family bounds its waits against.
    pub clock: &'static dyn Clock,
    /// The PCI functions units are, for a family that raises its faults
    /// through its own function's MSI, where the port owns them.
    pub function: Option<&'static dyn tairix_kernel_iommu_api::UnitFunction>,
    /// The resets the port holds, for a unit inside a master whose reset
    /// turns it off.
    pub reset: Option<&'static dyn DeviceReset>,
    /// The discovered node with an id, for the providers a master's facts
    /// name.
    pub node: &'a dyn Fn(u32) -> Option<HwNode>,
}

/// Why a unit discovery reported is not translating.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// No family here drives it.
    Unmatched,
    /// Its node names no register window, or one the port cannot map.
    NoRegisters,
    /// Its node grants it no one window it masters memory through
    /// untranslated: what it walks and writes is named by physical address,
    /// which a bus that moves or splits its window would misdirect.
    NoDmaWindow,
    /// Its node does not say it snoops the CPU's caches, through which every
    /// family writes its tables and reads its queues and records.
    Unsnooped,
    /// Its platform states no width for the physical addresses it names, and
    /// its registers state none either.
    NoWidth,
    /// Its family could not take it over or enable it.
    Unit(IommuError),
    /// It is part of its master, whose reset — which turns it off — no
    /// reset the kernel holds names.
    Unheld,
}

/// The limit its bus carries `node`'s unit's DMA up to, and that DMA's
/// coherence: those of the one window its node grants it untranslated, as
/// every family names physical addresses to its unit. A translated window
/// beside it is no way to its tables; two untranslated would be ambiguous.
fn bus_grant(node: &HwNode) -> Result<(u64, DmaCoherence), Refusal> {
    let mut untranslated = node.resources().iter().filter(|resource| {
        resource.kind() == Some(HwResourceKind::Dma) && !resource.is_translated_dma_window()
    });
    let (Some(window), None) = (untranslated.next(), untranslated.next()) else {
        return Err(Refusal::NoDmaWindow);
    };
    let grant = dma_constraint(window).map_err(|_| Refusal::NoDmaWindow)?;
    let limit = match grant.addr_limit {
        0 => UNBOUNDED_BUS,
        limit => limit,
    };
    Ok((limit, grant.coherence))
}

/// The width its platform states for the physical addresses `node`'s unit
/// names, without which a family whose registers state none cannot take it
/// over.
fn stated_width(node: &HwNode) -> Result<u32, Refusal> {
    node.property(HwProperty::PhysicalAddressBits)
        .and_then(|bits| u32::try_from(bits).ok())
        .ok_or(Refusal::NoWidth)
}

/// Whether `node` is a device a unit inside it translates: what discovery
/// finds a family for although it is no unit's node.
#[must_use]
pub fn integrated(node: &HwNode) -> bool {
    family_of(node) == Ok(DmaUnitFamily::V3d)
}

/// The stream the unit inside master `node` knows it by, where one does:
/// the unit is the master's own, so no topology names it.
#[must_use]
pub fn integrated_stream(node: &HwNode) -> Option<IommuStreams> {
    if !integrated(node) {
        return None;
    }
    IommuStreams::new(node.id(), tairix_kernel_iommu_v3d::STREAM, 1).ok()
}

/// The page `page` names of a window master `node` has, where it lies
/// within the window.
fn page_of(node: &HwNode, page: tairix_kernel_iommu_v3d::Page) -> Option<Range<u64>> {
    let window = node
        .resources()
        .iter()
        .find(|r| r.is_window_named(page.window))?;
    let start = window.base().checked_add(page.offset)?;
    let end = start.checked_add(tairix_kernel_iommu_v3d::PAGE_LEN)?;
    (end <= window.base().saturating_add(window.length())).then_some(start..end)
}

/// Every register window a unit's node names, or the page of its master's a
/// unit inside one fills: what no process may map, whether or not a family
/// brings the unit up.
pub fn register_windows(node: &HwNode) -> impl Iterator<Item = Range<u64>> + '_ {
    let inside = integrated(node);
    node.resources()
        .iter()
        .filter(move |r| !inside && r.kind() == Some(HwResourceKind::Mmio))
        .map(|r| r.base()..r.base().saturating_add(r.length()))
        .chain(page_of(node, tairix_kernel_iommu_v3d::MMU_PAGE).filter(|_| inside))
}

/// The reset line the kernel holds for master `node`: the one its reset fact
/// names, with the power domain its fact names where it states one, where
/// the port holds them.
fn held_line(
    node: &HwNode,
    env: &UnitEnv<'_>,
    reset: &dyn DeviceReset,
) -> Option<tairix_arch_api::ResetLine> {
    let mut resets = node.resets();
    let mut domains = node.power_domains();
    // One of each at most: a second would be a reset or a domain the kernel
    // does not hold.
    let (provider, index) = resets.next()?;
    let domain = domains.next();
    if resets.next().is_some() || domains.next().is_some() {
        return None;
    }
    let provider = (env.node)(provider)?;
    let domain = match domain {
        Some((at, index)) => Some(((env.node)(at)?, index)),
        None => None,
    };
    reset.line(
        &provider,
        index,
        domain.as_ref().map(|(node, index)| (node, *index)),
    )
}

/// Take over the unit inside master `node`, whose walks cross the master's
/// bus up to `bus_limit`: the pages of its windows the family names, mapped
/// for the kernel; the master held through the reset the kernel holds for
/// it; its tables written back, its walks not snooping.
fn integrated_unit(node: &HwNode, env: &UnitEnv<'_>, bus_limit: u64) -> Result<Unit, Refusal> {
    use tairix_kernel_iommu_v3d::{Pages, CORE_PAGE, HUB_PAGE, MMU_PAGE};
    let [Some(mmu), Some(hub), Some(core)] =
        [MMU_PAGE, HUB_PAGE, CORE_PAGE].map(|page| page_of(node, page))
    else {
        return Err(Refusal::NoRegisters);
    };
    let coherence = env.coherence.ok_or(Refusal::Unsnooped)?;
    let reset = env.reset.ok_or(Refusal::Unheld)?;
    let line = held_line(node, env, reset).ok_or(Refusal::Unheld)?;
    let map = |page: Range<u64>| map_registers(env, page.start, page.end - page.start);
    let pages = Pages {
        mmu: map(mmu)?,
        hub: map(hub)?,
        core: map(core)?,
    };
    let unit = tairix_kernel_iommu_v3d::V3dUnit::new(
        pages, env.frames, coherence, env.clock, reset, line, bus_limit,
    )
    .and_then(kept)
    .map_err(Refusal::Unit)?;
    Ok(Unit {
        node: node.id(),
        unit,
        reserved: Vec::new(),
        faults: FaultSignal::Requests,
        family: DmaUnitFamily::V3d,
        counts: FaultCounts::default(),
        requested: RequestedFaults::default(),
    })
}

/// Take over the unit at `node` with the family whose bind table matches it.
///
/// # Errors
///
/// The [`Refusal`] saying why the unit stays untranslated.
pub fn take_over(node: &HwNode, env: &UnitEnv<'_>) -> Result<Unit, Refusal> {
    let family = family_of(node)?;
    let (bus_limit, coherence) = bus_grant(node)?;
    if family == DmaUnitFamily::V3d {
        return integrated_unit(node, env, bus_limit);
    }
    if coherence != DmaCoherence::Snooped {
        return Err(Refusal::Unsnooped);
    }
    let mut reserved = Vec::new();
    reserved
        .try_reserve(node.resources().len())
        .map_err(|_| Refusal::Unit(IommuError::Exhausted))?;
    reserved.extend(
        node.resources()
            .iter()
            .filter_map(|r| r.iommu_reserved().ok()),
    );
    let faults = WiredFaults::of(node);
    // Serving faults routes them to the wired line the node names, or else
    // as a message; a family that must know is told as the unit is taken
    // over, the one time it may be.
    let signalling = if faults.is_some() {
        Signalling::Wired
    } else {
        Signalling::Message
    };
    let unit = match family {
        DmaUnitFamily::Unmatched | DmaUnitFamily::V3d => return Err(Refusal::Unmatched),
        DmaUnitFamily::Vtd => {
            let width = stated_width(node)?;
            tairix_kernel_iommu_vtd::VtdUnit::new(
                first_window(node, env)?,
                env.frames,
                env.coherence,
                env.clock,
                width,
                bus_limit,
            )
            .and_then(kept)
        }
        DmaUnitFamily::AmdVi => {
            let width = stated_width(node)?;
            let function = env.function.map(|function| (function, node.address()));
            tairix_kernel_iommu_amdvi::AmdViUnit::new(
                first_window(node, env)?,
                env.frames,
                env.clock,
                function,
                width,
                bus_limit,
            )
            .and_then(kept)
        }
        DmaUnitFamily::Smmuv3 => tairix_kernel_iommu_smmuv3::Smmuv3Unit::new(
            first_window(node, env)?,
            env.frames,
            env.clock,
            bus_limit,
        )
        .and_then(kept),
        DmaUnitFamily::Riscv => tairix_kernel_iommu_riscv::RiscvUnit::new(
            first_window(node, env)?,
            env.frames,
            env.coherence,
            env.clock,
            signalling,
            bus_limit,
        )
        .and_then(kept),
        DmaUnitFamily::VirtioPci => return virtio_function(node, env, reserved, faults, bus_limit),
        DmaUnitFamily::VirtioMmio => {
            let window = first_window(node, env)?;
            let transport = tairix_virtio::MmioTransport::new(window)
                .ok()
                .filter(|transport| {
                    transport
                        .window()
                        .read_u32(tairix_virtio::transport_mmio::regs::DEVICE_ID)
                        == Ok(tairix_kernel_iommu_virtio::DEVICE_ID)
                })
                .ok_or(Refusal::Unit(IommuError::Hardware))?;
            // A slot raises its interrupt on its line alone.
            tairix_kernel_iommu_virtio::VirtioIommuUnit::new(
                transport,
                env.frames,
                env.clock,
                None,
                Signalling::Wired,
                bus_limit,
            )
            .and_then(kept)
        }
    };
    Ok(Unit {
        node: node.id(),
        unit: unit.map_err(Refusal::Unit)?,
        reserved,
        faults: fault_signal(family, faults, || Ok(0)).map_err(Refusal::Unit)?,
        family,
        counts: FaultCounts::default(),
        requested: RequestedFaults::default(),
    })
}

/// The families a unit is matched to, and the name each is matched as.
const FAMILIES: [(DmaUnitFamily, &str); 7] = [
    (DmaUnitFamily::Vtd, "vtd"),
    (DmaUnitFamily::AmdVi, "amdvi"),
    (DmaUnitFamily::Smmuv3, "smmuv3"),
    (DmaUnitFamily::Riscv, "riscv"),
    (DmaUnitFamily::VirtioPci, "virtio-pci"),
    (DmaUnitFamily::VirtioMmio, "virtio-mmio"),
    (DmaUnitFamily::V3d, "v3d"),
];

/// The family `node` is matched to.
///
/// # Errors
///
/// [`Refusal::Unmatched`] where none is.
fn family_of(node: &HwNode) -> Result<DmaUnitFamily, Refusal> {
    let key = |compatible| HwMatchKey::compatible(compatible).map_err(|_| Refusal::Unmatched);
    let bind = |key| {
        [DriverBindKey {
            priority: 1,
            reserved0: 0,
            key,
        }]
    };
    let keys = [
        bind(key(tairix_kernel_iommu_vtd::COMPATIBLE)?),
        bind(key(tairix_kernel_iommu_amdvi::COMPATIBLE)?),
        bind(key(tairix_kernel_iommu_smmuv3::COMPATIBLE)?),
        bind(key(tairix_kernel_iommu_riscv::COMPATIBLE)?),
        bind(key(tairix_kernel_iommu_virtio::COMPATIBLE)?),
        bind(key(tairix_virtio::transport_mmio::COMPATIBLE.as_bytes())?),
        bind(key(tairix_kernel_iommu_v3d::COMPATIBLE)?),
    ];
    let candidates: [DriverCandidate<'_>; FAMILIES.len()] =
        core::array::from_fn(|at| DriverCandidate {
            path: FAMILIES[at].1,
            bind_keys: &keys[at],
        });
    match tairix_devmatch::resolve(node.match_keys(), &candidates) {
        MatchResolution::Winner { candidate, .. } => Ok(FAMILIES[candidate].0),
        _ => Err(Refusal::Unmatched),
    }
}

/// The first register window `node` names, mapped for the kernel.
fn first_window(node: &HwNode, env: &UnitEnv<'_>) -> Result<RegisterWindow, Refusal> {
    let window = node
        .resources()
        .iter()
        .find(|r| r.kind() == Some(HwResourceKind::Mmio))
        .ok_or(Refusal::NoRegisters)?;
    map_registers(env, window.base(), window.length())
}

/// The registers at `[base, base + length)`, mapped uncached for the kernel
/// unless a window already made reaches any of them.
fn map_registers(env: &UnitEnv<'_>, base: u64, length: u64) -> Result<RegisterWindow, Refusal> {
    let len = usize::try_from(length).map_err(|_| Refusal::NoRegisters)?;
    let end = base.checked_add(length).ok_or(Refusal::NoRegisters)?;
    let mut mapped = env
        .mapped
        .0
        .try_borrow_mut()
        .map_err(|_| Refusal::NoRegisters)?;
    if mapped
        .iter()
        .any(|made| made.start < end && base < made.end)
    {
        return Err(Refusal::NoRegisters);
    }
    mapped
        .try_reserve(1)
        .map_err(|_| Refusal::Unit(IommuError::Exhausted))?;
    let registers = (env.mmio)(base, len).ok_or(Refusal::NoRegisters)?;
    mapped.push(base..end);
    // SAFETY: the port mapped exactly `len` bytes of registers uncached for
    // the kernel's life. No other window made here reaches them, and nothing
    // else in the kernel maps a unit's registers, so this window is the only
    // reference to the mapping; a process mapping the same registers does so
    // through a mapping of its own.
    Ok(unsafe { RegisterWindow::from_mapping(base, registers, len) })
}

/// Take over the virtio-iommu that is the PCI function `node` names: its
/// four configuration windows, which discovery placed on the node and so
/// guards from every process, mapped for the kernel; its own bus mastering
/// on, its queues being its DMA; and its interrupt raised on the line
/// `faults` names, else through its MSI-X entry where it has one, else on its
/// pin, which nothing hears. Its queues cross its bus up to `bus_limit`.
fn virtio_function(
    node: &HwNode,
    env: &UnitEnv<'_>,
    reserved: Vec<IommuReservedWindow>,
    faults: Option<WiredFaults>,
    bus_limit: u64,
) -> Result<Unit, Refusal> {
    let function = env.function.ok_or(Refusal::NoRegisters)?;
    let address = node.address();
    let faults = fault_signal(DmaUnitFamily::VirtioPci, faults, || {
        function.msix_entries(address)
    })
    .map_err(Refusal::Unit)?;
    let signalling = if faults == FaultSignal::Message {
        Signalling::Message
    } else {
        Signalling::Wired
    };
    let regions = function.virtio_windows(address).map_err(Refusal::Unit)?;
    let guarded = |(base, len): (u64, usize)| {
        let end = base.saturating_add(len as u64);
        register_windows(node).any(|window| window.start <= base && end <= window.end)
    };
    let all = [regions.common, regions.notify, regions.isr, regions.device];
    if !all.into_iter().all(guarded) {
        return Err(Refusal::NoRegisters);
    }
    let map = |(base, len): (u64, usize)| map_registers(env, base, len as u64);
    let windows = tairix_virtio::PciTransportWindows {
        common: map(regions.common)?,
        notify: map(regions.notify)?,
        isr: map(regions.isr)?,
        device: map(regions.device)?,
        notify_off_multiplier: regions.notify_off_multiplier,
    };
    let entry =
        (signalling == Signalling::Message).then_some(tairix_kernel_iommu_virtio::MSIX_ENTRY);
    let mut transport = tairix_virtio::PciTransport::new(windows, entry)
        .map_err(|_| Refusal::Unit(IommuError::Hardware))?;
    // Whatever firmware left its queues pointing at is forgotten before the
    // function may master anything.
    tairix_virtio::transport::Transport::reset(&mut transport)
        .map_err(|_| Refusal::Unit(IommuError::Hardware))?;
    function.set_master(address, true).map_err(Refusal::Unit)?;
    let unit = tairix_kernel_iommu_virtio::VirtioIommuUnit::new(
        transport,
        env.frames,
        env.clock,
        Some((function, address)),
        signalling,
        bus_limit,
    )
    .and_then(kept)
    .map_err(|err| {
        // The device was given up on: nothing of the kernel's is its to reach.
        let _ = function.set_master(address, false);
        Refusal::Unit(err)
    })?;
    Ok(Unit {
        node: node.id(),
        unit,
        reserved,
        faults,
        family: DmaUnitFamily::VirtioPci,
        counts: FaultCounts::default(),
        requested: RequestedFaults::default(),
    })
}

/// How a unit of `family` raises its faults: on the line its node names,
/// else as a message — a virtio-iommu function only through the MSI-X entry
/// `msix_entries` says it has, a virtio-mmio slot never, its one line being
/// all it has — else on a line nothing hears.
fn fault_signal(
    family: DmaUnitFamily,
    wired: Option<WiredFaults>,
    msix_entries: impl FnOnce() -> Result<u16, IommuError>,
) -> Result<FaultSignal, IommuError> {
    Ok(match (wired, family) {
        (Some(wired), _) => FaultSignal::Wired(wired),
        (None, DmaUnitFamily::VirtioPci)
            if msix_entries()? > tairix_kernel_iommu_virtio::MSIX_ENTRY =>
        {
            FaultSignal::Message
        }
        (None, DmaUnitFamily::VirtioPci | DmaUnitFamily::VirtioMmio) => FaultSignal::Unheard,
        (None, _) => FaultSignal::Message,
    })
}

/// `unit`, kept for the kernel's life: a unit's tables are never freed, so
/// neither is the driver holding them.
fn kept<U: IommuUnit + 'static>(unit: U) -> Result<&'static dyn IommuUnit, IommuError> {
    let mut slot = Vec::new();
    slot.try_reserve_exact(1)
        .map_err(|_| IommuError::Exhausted)?;
    slot.push(unit);
    let kept: &'static [U] = crate::forever(slot.into_boxed_slice());
    kept.first()
        .map(|unit| unit as &dyn IommuUnit)
        .ok_or(IommuError::Exhausted)
}

/// What became of a discovered unit.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UnitOutcome {
    /// It translates, keeping its domains' translations where named; what
    /// telling the functions behind it found mastering DMA as it took over,
    /// though firmware keeps no window for them, to stop came to.
    Translating(Quiesced, Tables),
    /// It translates nothing, for the refusal named, so every function
    /// behind it was told to stop, firmware's windows kept for none.
    Stranded(Refusal, Quiesced),
}

/// A discovered unit that translates nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Stranded {
    /// Its node.
    pub node: u32,
    /// The family its node matched, [`DmaUnitFamily::Unmatched`] for none.
    pub family: DmaUnitFamily,
    /// Why it translates nothing.
    pub refusal: Refusal,
}

impl Stranded {
    /// The unit at `node`, which translates nothing for `refusal`: a unit no
    /// family drives names none.
    #[must_use]
    pub fn of(node: &HwNode, refusal: Refusal) -> Self {
        let family = match refusal {
            Refusal::Unmatched => Err(refusal),
            Refusal::NoRegisters
            | Refusal::NoDmaWindow
            | Refusal::Unsnooped
            | Refusal::NoWidth
            | Refusal::Unit(_)
            | Refusal::Unheld => family_of(node),
        };
        Self {
            node: node.id(),
            family: family.unwrap_or(DmaUnitFamily::Unmatched),
            refusal,
        }
    }
}

/// How a node's DMA reaches memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DmaPath {
    /// Through units translating here: its carves map into its domain, from
    /// frames wholly below `output_limit`.
    Translated {
        /// The exclusive physical address every unit it crosses can name up
        /// to.
        output_limit: u64,
        /// Through a unit inside the device itself, which holds the device in
        /// reset until its driver resets it.
        inside: bool,
    },
    /// Around every unit: its carves take physical addresses and the
    /// quarantine.
    Untranslated,
    /// Through `unit`, which translates nothing here, or a record that could
    /// not be read (`unit` [`None`]): it masters no DMA at all.
    Stranded {
        /// The unit its DMA would cross.
        unit: Option<u32>,
    },
}

impl DmaPath {
    /// The path's name in audit records.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Translated { .. } => "translated",
            Self::Untranslated => "untranslated",
            Self::Stranded { .. } => "stranded",
        }
    }
}

/// Stream ranges one node names: its resources bound how many.
type Streams = ArrayVec<IommuStreams, HW_NODE_MAX_RESOURCES>;

/// The doorbells one node's interrupt messages are written to.
type Doorbells = ArrayVec<Range<u64>, HW_NODE_MAX_RESOURCES>;

/// A unit, by its index in the facility, and a group on it.
type GroupKey = (usize, u32);

/// What a translated node's tree entry says of its DMA.
struct Identity {
    unit: usize,
    group: u32,
    /// The streams naming the node's own functions.
    requester: Streams,
    /// The further streams the fabric delivers its DMA as.
    aliases: Streams,
    /// Where its interrupt messages are written, which its domain maps so
    /// they arrive.
    doorbells: Doorbells,
}

impl Identity {
    fn group_key(&self) -> GroupKey {
        (self.unit, self.group)
    }

    /// Every stream the node's DMA arrives as, once each, ascending.
    fn streams(&self) -> Result<Vec<u32>, DmaError> {
        let ranges = || {
            self.requester
                .as_slice()
                .iter()
                .chain(self.aliases.as_slice())
        };
        let count = ranges().try_fold(0usize, |total, range| {
            total.checked_add(usize::try_from(range.count()).ok()?)
        });
        let mut streams = Vec::new();
        streams
            .try_reserve_exact(count.ok_or(DmaError::Translation)?)
            .map_err(|_| DmaError::Alloc(AllocError::OutOfMemory))?;
        streams.extend(ranges().flat_map(|range| stream_ids(*range)));
        streams.sort_unstable();
        streams.dedup();
        Ok(streams)
    }
}

/// The kernel's DMA translation.
pub struct Translation {
    units: Vec<Unit>,
    /// Units discovered, whether or not they translate: one that does not
    /// strands its devices, which master no DMA.
    discovered: usize,
    /// The discovered units that translate nothing, and why.
    stranded: Vec<Stranded>,
    /// Every discovered unit's register window, whatever became of the unit.
    guarded: Vec<Range<u64>>,
    /// What the platform's PCI segments decode, in whole pages, ascending and
    /// apart: no domain hands out an IOVA there.
    peers: Vec<Range<u64>>,
    tree: &'static dyn HwTreeSource,
    audit: &'static (dyn Sink + Sync),
    mastering: Option<Mastering>,
    owners: SpinLock<Owners>,
    /// Streams no owner holds, each keeping its firmware windows.
    firmware: SpinLock<HashMap<(usize, u32), Domain<'static>, BuildFastHash>>,
    /// Every unit's remapping table is built.
    remap_prepared: AtomicBool,
    /// Carves freed while their owners live, awaiting the invalidation that
    /// confirms them gone.
    batch: SpinLock<deferred::Batch>,
}

struct Owners {
    /// Each node's latest owner. A revoked one stays, so its generation
    /// carves nothing more, until the node leaves the tree — and for good if
    /// its end was not confirmed.
    nodes: HashMap<u32, Arc<Owner>, BuildFastHash>,
    /// Each group's latest owner: while it lives no other node's owner may
    /// take the group, and one whose end was not confirmed keeps it for good.
    groups: HashMap<GroupKey, Arc<Owner>, BuildFastHash>,
    /// The node whose owner last attached each stream, by unit and stream,
    /// so a fault is laid at its device's door. Written only once an
    /// adoption has attached the stream.
    streams: HashMap<(usize, u32), u32, BuildFastHash>,
    /// Streams of owners published and not yet attached or restored, which
    /// `streams` holds room for beside its own.
    awaited: usize,
}

impl Owners {
    /// Record `owner` for its node and its group if neither record has moved
    /// since it was read — still `predecessor` and `holder` — answering
    /// whether it did. Room for every stream the owner will attach is taken
    /// here, beside that of every owner published before it and still
    /// adopting, so indexing them once attached cannot fail.
    fn publish(
        &mut self,
        owner: &Arc<Owner>,
        predecessor: Option<&Arc<Owner>>,
        holder: Option<&Arc<Owner>>,
    ) -> Result<bool, DmaError> {
        let key = owner.identity.group_key();
        if !same(self.nodes.get(&owner.node), predecessor) || !same(self.groups.get(&key), holder) {
            return Ok(false);
        }
        let out_of_memory = |_| DmaError::Alloc(AllocError::OutOfMemory);
        self.nodes.try_reserve(1).map_err(out_of_memory)?;
        self.groups.try_reserve(1).map_err(out_of_memory)?;
        let awaited = self.awaited + owner.streams.len();
        self.streams.try_reserve(awaited).map_err(out_of_memory)?;
        self.awaited = awaited;
        let _ = self.nodes.try_insert(owner.node, Arc::clone(owner));
        let _ = self.groups.try_insert(key, Arc::clone(owner));
        Ok(true)
    }

    /// Lay the streams `owner`'s adoption attached at its node's door.
    fn attached(&mut self, owner: &Owner) {
        for &stream in &owner.streams {
            // Room was taken at publication, so this cannot allocate.
            let _ = self
                .streams
                .try_insert((owner.identity.unit, stream), owner.node);
        }
        self.awaited = self.awaited.saturating_sub(owner.streams.len());
    }

    /// Put each record `owner`, whose adoption failed, holds back as it was.
    fn restore(
        &mut self,
        owner: &Arc<Owner>,
        predecessor: Option<Arc<Owner>>,
        holder: Option<Arc<Owner>>,
    ) {
        put_back(&mut self.nodes, owner.node, owner, predecessor);
        put_back(&mut self.groups, owner.identity.group_key(), owner, holder);
        self.awaited = self.awaited.saturating_sub(owner.streams.len());
    }

    /// Forget `owner`, whose node left the tree and whose end the unit
    /// confirmed, wherever it is still the record.
    fn forget(&mut self, owner: &Arc<Owner>) {
        if same(self.nodes.get(&owner.node), Some(owner)) {
            self.nodes.remove(&owner.node);
        }
        let key = owner.identity.group_key();
        if same(self.groups.get(&key), Some(owner)) {
            self.groups.remove(&key);
        }
        let (unit, node) = (owner.identity.unit, owner.node);
        self.streams
            .retain(|&(at, _), &mut holder| at != unit || holder != node);
    }
}

fn same(current: Option<&Arc<Owner>>, expected: Option<&Arc<Owner>>) -> bool {
    match (current, expected) {
        (None, None) => true,
        (Some(current), Some(expected)) => Arc::ptr_eq(current, expected),
        _ => false,
    }
}

/// Make `previous` `key`'s record again if `owner` still holds it, or forget
/// the key when there was none.
fn put_back<K: core::hash::Hash + Eq>(
    records: &mut HashMap<K, Arc<Owner>, BuildFastHash>,
    key: K,
    owner: &Arc<Owner>,
    previous: Option<Arc<Owner>>,
) {
    if !same(records.get(&key), Some(owner)) {
        return;
    }
    match previous {
        // The key is present, so the replacement cannot allocate.
        Some(previous) => {
            let _ = records.try_insert(key, previous);
        }
        None => {
            records.remove(&key);
        }
    }
}

struct Owner {
    generation: u64,
    node: u32,
    identity: Identity,
    /// Every stream its domain translates, ascending: the identity's, once
    /// each, worked out at its first carve so its end allocates nothing.
    streams: Vec<u32>,
    /// When it began, which orders its function's bus-mastering changes.
    epoch: u64,
    state: SpinLock<OwnerState>,
    /// Whether a carve of this owner was audited as unconfirmed: once per
    /// owner, so a driver retrying it cannot flood the log.
    unconfirmed: AtomicBool,
    /// The last admission refused its group, audited once each for the same
    /// reason.
    refused: AtomicU64,
}

/// No admission's generation: they count up from the kernel's.
const NONE_REFUSED: u64 = u64::MAX;

impl Owner {
    fn master(&self) -> MasterOwner {
        MasterOwner {
            node: self.node,
            generation: self.generation,
            epoch: self.epoch,
        }
    }
}

enum OwnerState {
    /// Held under the owner's lock while its domain is made; never seen.
    Adopting,
    Live(Contexts),
    /// Its domain could not be made; the node's and the group's records went
    /// back to what was there before.
    Unadopted(DmaError),
    Revoked {
        confirmed: bool,
    },
}

/// The context a carve naming none maps into: an owner's first domain.
const FIRST_CONTEXT: u32 = 0;

/// An owner's domains: its first, which a carve naming no context maps into,
/// and on a unit inside its master each context the owner made, its streams
/// attached to one at a time.
struct Contexts {
    /// By id, ascending; the first's is [`FIRST_CONTEXT`].
    domains: Vec<(u32, Domain<'static>)>,
    next: u32,
    /// Places `domains` holds for contexts being made.
    reserved: usize,
    /// Whose domain the owner's streams are attached to.
    current: Option<u32>,
    /// A switch failed, leaving the device's memory traffic stopped until a
    /// reset.
    stopped: bool,
}

impl Contexts {
    /// Room for an owner's first domain, had before it is made.
    fn room() -> Result<Vec<(u32, Domain<'static>)>, DmaError> {
        let mut room = Vec::new();
        room.try_reserve(1)
            .map_err(|_| DmaError::Alloc(AllocError::OutOfMemory))?;
        Ok(room)
    }

    /// The contexts of an owner whose first domain is `domain`, held in
    /// `room`.
    fn first(mut room: Vec<(u32, Domain<'static>)>, domain: Domain<'static>) -> Self {
        // `room` holds a place, so this never allocates.
        room.push((FIRST_CONTEXT, domain));
        Self {
            domains: room,
            next: FIRST_CONTEXT + 1,
            reserved: 0,
            current: Some(FIRST_CONTEXT),
            stopped: false,
        }
    }

    fn at(&self, context: u32) -> Result<usize, Errno> {
        self.domains
            .binary_search_by_key(&context, |&(id, _)| id)
            .map_err(|_| Errno::NotFound)
    }

    fn domain(&mut self, context: u32) -> Option<&mut Domain<'static>> {
        let at = self.at(context).ok()?;
        self.domains.get_mut(at).map(|(_, domain)| domain)
    }

    /// Hold a place and an id for a context about to be made, so its domain
    /// is never refused one once made.
    fn reserve(&mut self) -> Result<u32, Errno> {
        let id = self.next;
        let next = id.checked_add(1).ok_or(Errno::OutOfMemory)?;
        let reserved = self.reserved.checked_add(1).ok_or(Errno::OutOfMemory)?;
        self.domains
            .try_reserve(reserved)
            .map_err(|_| Errno::OutOfMemory)?;
        self.reserved = reserved;
        self.next = next;
        Ok(id)
    }

    /// Give context `id` the place [`Self::reserve`] held for it.
    fn add(&mut self, id: u32, domain: Domain<'static>) {
        self.reserved = self.reserved.saturating_sub(1);
        // Contexts made at once may arrive out of their ids' order.
        let at = self.domains.partition_point(|&(other, _)| other < id);
        self.domains.insert(at, (id, domain));
    }

    /// Give back a place [`Self::reserve`] held for a context not made.
    fn unreserve(&mut self) {
        self.reserved = self.reserved.saturating_sub(1);
    }

    /// End context `context` — one the owner made, never its first — unless
    /// it is current, still maps a carve, or may still be walked for a stream
    /// a switch left. One its unit could not let go of stays, to be ended
    /// again.
    fn end(&mut self, context: u32) -> Result<(), Errno> {
        let at = self.at(context)?;
        let current = self.current == Some(context);
        let (_, domain) = self.domains.get(at).ok_or(Errno::NotFound)?;
        if current || !domain.streams().is_empty() || domain.mapped() > 0 {
            return Err(Errno::Busy);
        }
        let (id, domain) = self.domains.remove(at);
        domain.destroy().map_err(|(kept, _)| {
            // Back where it was, in the room its removal left.
            self.domains.insert(at, (id, kept));
            Errno::DeviceFault
        })
    }

    /// The domains at `from` and `to`, two places in the list.
    fn pair(
        &mut self,
        from: usize,
        to: usize,
    ) -> Option<(&mut Domain<'static>, &mut Domain<'static>)> {
        let (low, high) = (from.min(to), from.max(to));
        let (below, above) = self.domains.split_at_mut(high);
        let (low, high) = (&mut below.get_mut(low)?.1, &mut above.first_mut()?.1);
        Some(if from < to { (low, high) } else { (high, low) })
    }

    /// Make `context`'s domain translate `streams`: each handed over from the
    /// current domain in one switch, or attached where none is current. A
    /// switch the unit could not make leaves the device stopped, and every
    /// switch is refused until a reset.
    fn make_current(&mut self, context: u32, streams: &[u32]) -> Result<(), Errno> {
        if self.stopped {
            return Err(Errno::DeviceFault);
        }
        if self.current == Some(context) {
            return Ok(());
        }
        let to = self.at(context)?;
        let from = self.current.map(|current| self.at(current)).transpose()?;
        for (moved, &stream) in streams.iter().enumerate() {
            let step = if let Some(from) = from {
                let (from, to) = self.pair(from, to).ok_or(Errno::NotFound)?;
                from.hand_over(stream, to)
            } else {
                let (_, domain) = self.domains.get_mut(to).ok_or(Errno::NotFound)?;
                domain.attach(stream)
            };
            match step {
                Ok(()) => {}
                // Refused before the unit was asked, and nothing moved yet.
                Err(IommuError::Exhausted) if moved == 0 => return Err(Errno::OutOfMemory),
                Err(_) => {
                    self.stopped = true;
                    return Err(Errno::DeviceFault);
                }
            }
        }
        self.current = Some(context);
        Ok(())
    }

    /// Confirm the unit still translates `streams` through `context`'s
    /// domain, which it may have silenced or stopped since it was made
    /// current: one it does not refuses every switch until a reset. One
    /// another call made no longer current is answered busy.
    fn confirm_current(&mut self, context: u32, streams: &[u32]) -> Result<(), Errno> {
        if self.stopped {
            return Err(Errno::DeviceFault);
        }
        if self.current != Some(context) {
            return Err(Errno::Busy);
        }
        let at = self.at(context)?;
        let (_, domain) = self.domains.get(at).ok_or(Errno::NotFound)?;
        if streams
            .iter()
            .any(|&stream| domain.confirm(stream).is_err())
        {
            self.stopped = true;
            return Err(Errno::DeviceFault);
        }
        Ok(())
    }

    /// Detach `streams` from every domain counting them, a switch that went
    /// unconfirmed having left some counted twice, so none is current: a
    /// reset brought the device back, or left it held.
    fn release(&mut self, streams: &[u32]) -> Result<(), Errno> {
        for (_, domain) in &mut self.domains {
            for &stream in streams {
                domain.detach(stream).map_err(|_| Errno::DeviceFault)?;
            }
        }
        self.current = None;
        self.stopped = false;
        Ok(())
    }

    fn mapped(&self) -> (usize, u64) {
        self.domains
            .iter()
            .fold((0, 0), |(count, bytes), (_, domain)| {
                (
                    count.saturating_add(domain.mapped()),
                    bytes.saturating_add(domain.mapped_bytes()),
                )
            })
    }

    /// Confirm gone what was freed from the first domain into the batch.
    fn confirm_removed(&mut self) -> bool {
        self.domain(FIRST_CONTEXT)
            .is_none_or(|domain| domain.confirm_removed().is_ok())
    }

    fn destroy(self) -> bool {
        self.domains
            .into_iter()
            .fold(true, |confirmed, (_, domain)| {
                domain.destroy().is_ok() && confirmed
            })
    }
}

impl Translation {
    /// Start translating through `units`: each stream firmware keeps a window
    /// for is attached to its firmware domain, the functions behind the unit
    /// still mastering without one are stopped, then each unit is enabled.
    /// `refused` are the units discovered and not taken over, each with why.
    /// `guarded` is every discovered unit's register window, kept from every
    /// process whether or not its unit translates; a carve the unit could not
    /// confirm is recorded to `audit`; bus mastering follows each owner
    /// through `mastering`, where the kernel owns configuration space. Each
    /// unit's outcome goes to `report`, by node. A unit refused, or one that
    /// did not enable, is stranded: every function behind it is told to stop,
    /// and none gets DMA, since nothing would confine it.
    #[must_use]
    pub fn start(
        units: Vec<Unit>,
        mut refused: Vec<Stranded>,
        guarded: Vec<Range<u64>>,
        tree: &'static dyn HwTreeSource,
        audit: &'static (dyn Sink + Sync),
        mastering: Option<Mastering>,
        report: &mut dyn FnMut(u32, UnitOutcome),
    ) -> Self {
        let strand =
            |node| mastering.map_or_else(Quiesced::default, |m| m.quiesce(node, &|_| false));
        for &Stranded { node, refusal, .. } in &refused {
            report(node, UnitOutcome::Stranded(refusal, strand(node)));
        }
        // Room for every unit that may not enable, so each is listed; one the
        // heap could not make room for is still reported.
        let _ = refused.try_reserve(units.len());
        let mut translation = Self {
            discovered: refused.len() + units.len(),
            stranded: refused,
            units,
            guarded,
            peers: Vec::new(),
            tree,
            audit,
            mastering,
            owners: SpinLock::new(Owners {
                nodes: HashMap::with_hasher(BuildFastHash::new()),
                groups: HashMap::with_hasher(BuildFastHash::new()),
                streams: HashMap::with_hasher(BuildFastHash::new()),
                awaited: 0,
            }),
            firmware: SpinLock::new(HashMap::with_hasher(BuildFastHash::new())),
            remap_prepared: AtomicBool::new(false),
            batch: SpinLock::new(deferred::Batch::new()),
        };
        // A unit that does not enable leaves the list in place, so the units
        // after it, whose firmware domains are not yet made, keep their index.
        let mut index = 0;
        while let Some(unit) = translation.units.get(index) {
            let (node, enable, family) = (unit.node, unit.unit, unit.family);
            for window in 0..unit.reserved.len() {
                let stream = translation.units[index].reserved[window].stream();
                translation.restore_firmware(index, stream);
            }
            let quiesced = translation
                .mastering
                .map_or_else(Quiesced::default, |mastering| {
                    mastering.quiesce(node, &|stream| translation.keeps_firmware(index, stream))
                });
            let outcome = match enable.enable() {
                Ok(()) => {
                    index += 1;
                    UnitOutcome::Translating(quiesced, enable.profile().tables)
                }
                Err(err) => {
                    translation
                        .firmware
                        .lock()
                        .retain(|&(unit, _), _| unit != index);
                    translation.units.remove(index);
                    if translation.stranded.try_reserve(1).is_ok() {
                        translation.stranded.push(Stranded {
                            node,
                            family,
                            refusal: Refusal::Unit(err),
                        });
                    }
                    // What firmware's windows kept mastering stops too: no
                    // unit keeps them.
                    let rest = strand(node);
                    UnitOutcome::Stranded(
                        Refusal::Unit(err),
                        Quiesced {
                            stopped: quiesced.stopped + rest.stopped,
                            refused: rest.refused,
                        },
                    )
                }
            };
            report(node, outcome);
        }
        translation
    }

    /// The translation, handing no domain an IOVA in `windows`: what the
    /// platform's PCI segments decode, where a device's DMA may reach a peer
    /// before its unit sees it. Each is widened to whole pages.
    #[must_use]
    pub fn avoiding(mut self, mut windows: Vec<Range<u64>>) -> Self {
        let last_page = !(IO_PAGE_SIZE - 1);
        for window in &mut windows {
            window.start &= last_page;
            window.end = window
                .end
                .checked_next_multiple_of(IO_PAGE_SIZE)
                .unwrap_or(last_page);
        }
        windows.retain(|window| window.start < window.end);
        windows.sort_unstable_by_key(|window| window.start);
        windows.dedup_by(|later, kept| {
            let joins = later.start <= kept.end;
            if joins {
                kept.end = kept.end.max(later.end);
            }
            joins
        });
        self.peers = windows;
        self
    }

    /// [`Self::start`] over `units` with none refused, the outcomes kept.
    #[cfg(test)]
    pub(crate) fn started(
        units: Vec<Unit>,
        guarded: Vec<Range<u64>>,
        tree: &'static dyn HwTreeSource,
        audit: &'static (dyn Sink + Sync),
        mastering: Option<Mastering>,
    ) -> (Self, Vec<(u32, UnitOutcome)>) {
        let mut outcomes = Vec::new();
        let translation = Self::start(
            units,
            Vec::new(),
            guarded,
            tree,
            audit,
            mastering,
            &mut |node, outcome| {
                outcomes.push((node, outcome));
            },
        );
        (translation, outcomes)
    }

    /// How `node`'s DMA reaches memory: translated only where every unit it
    /// names translates here, and stranded where any it names does not, where
    /// it names no stream of a unit inside it, or where its record cannot be
    /// read.
    #[must_use]
    pub fn dma_path(&self, node: u32) -> DmaPath {
        let Some(entry) = self.tree.node(node).ok().flatten() else {
            return DmaPath::Stranded { unit: None };
        };
        let named = || {
            entry
                .resources()
                .iter()
                .filter_map(|r| r.iommu_streams().ok())
        };
        // No topology names a unit inside its device, only the stream
        // discovery states on the device's node: one whose node could not
        // hold it would master memory nothing confines.
        if integrated(&entry) && !named().any(|streams| streams.unit() == node) {
            return DmaPath::Stranded { unit: Some(node) };
        }
        let mut path = DmaPath::Untranslated;
        for streams in named() {
            let Some(unit) = self.unit_index(streams.unit()) else {
                return DmaPath::Stranded {
                    unit: Some(streams.unit()),
                };
            };
            let unit = self.units[unit].unit;
            let (reach, here) = (
                unit.profile().reach.output_limit(),
                unit.integrated().is_some(),
            );
            path = match path {
                DmaPath::Translated {
                    output_limit,
                    inside,
                } => DmaPath::Translated {
                    output_limit: output_limit.min(reach),
                    inside: inside || here,
                },
                _ => DmaPath::Translated {
                    output_limit: reach,
                    inside: here,
                },
            };
        }
        path
    }

    /// Whether some discovered unit translates nothing.
    #[must_use]
    pub fn strands(&self) -> bool {
        self.units.len() < self.discovered
    }

    /// Whether `[base, base + len)` reaches into any discovered unit's
    /// registers.
    #[must_use]
    pub fn guards(&self, base: u64, len: u64) -> bool {
        let end = base.saturating_add(len);
        self.guarded
            .iter()
            .any(|window| base < window.end && window.start < end)
    }

    /// Units translating.
    #[must_use]
    pub fn units(&self) -> usize {
        self.units.len()
    }

    /// End the domain of `node`'s owner admitted as `generation`: its
    /// function stops mastering, its streams are blocked and the unit's
    /// caches confirmed clean, so nothing it mapped stays reachable, and the
    /// generation carves nothing more. Returns whether the unit confirmed it;
    /// an end it could not confirm is audited.
    pub fn revoke(&self, node: u32, generation: u64) -> bool {
        let owner = self.owners.lock().nodes.get(&node).cloned();
        owner
            .filter(|owner| owner.generation == generation)
            .is_none_or(|owner| self.retire(&owner))
    }

    /// `node` has left the tree: end its owner's domain, whatever its
    /// generation, and forget the node. Whether the unit confirmed the end;
    /// one it could not keeps the owner recorded.
    ///
    /// The unit's waits run outside the owners lock: a node gone from the
    /// tree takes no new owner, so the entry can only still be this one.
    pub fn forget(&self, node: u32) -> bool {
        let Some(owner) = self.owners.lock().nodes.get(&node).cloned() else {
            return true;
        };
        if !self.retire(&owner) {
            return false;
        }
        self.owners.lock().forget(&owner);
        true
    }

    /// The node whose owner last attached `stream` on unit `unit`, if any
    /// owner was ever recorded for it.
    fn node_of(&self, unit: usize, stream: u32) -> Option<u32> {
        self.owners.lock().streams.get(&(unit, stream)).copied()
    }

    fn unit_index(&self, node: u32) -> Option<usize> {
        self.units.iter().position(|unit| unit.node == node)
    }

    /// The unit inside `owner`'s master that translates its DMA, if one does.
    fn integrated_unit(&self, owner: &Owner) -> Option<&'static dyn IntegratedUnit> {
        self.units.get(owner.identity.unit)?.unit.integrated()
    }

    /// `node`'s owner admitted as `generation`, its unit one inside its
    /// master: the owner a context request names.
    fn context_owner(
        &self,
        node: u32,
        generation: u64,
    ) -> Result<(Arc<Owner>, &'static dyn IntegratedUnit), Errno> {
        let owner = self
            .owner(node, generation)
            .map_err(crate::live_producer::dma_errno)?;
        let integrated = self.integrated_unit(&owner).ok_or(Errno::NotSupported)?;
        Ok((owner, integrated))
    }

    /// What a context asked to reach `aperture` on `node`'s unit holds while
    /// it lives: what making one charges its owner, figured from the aperture
    /// in whole pages, as its domain is made.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] where no unit inside `node` makes its owner's
    /// domains current in turn, [`Errno::OutOfRange`] for an aperture holding
    /// no page, and a carve's refusal where the node's identity cannot be
    /// read.
    pub fn context_bytes(&self, node: u32, aperture: u64) -> Result<u64, Errno> {
        let identity = self
            .identity_of(node)
            .map_err(crate::live_producer::dma_errno)?;
        let unit = self
            .units
            .get(identity.unit)
            .ok_or(Errno::NotSupported)?
            .unit;
        unit.integrated()
            .ok_or(Errno::NotSupported)?
            .domain_shape(Domain::unit_aperture(unit, aperture))
            .map(|shape| shape.bytes)
            .map_err(|_| Errno::OutOfRange)
    }

    /// What the first domain of `node`'s owner holds while it lives, on a
    /// unit inside its master: what the owner's first carve, switch or reset
    /// is charged.
    ///
    /// # Errors
    ///
    /// As [`Self::context_bytes`].
    pub fn first_context_bytes(&self, node: u32) -> Result<u64, Errno> {
        self.context_bytes(node, FIRST_APERTURE)
    }

    /// Make a context of `node`'s owner admitted as `generation`, asked to
    /// reach `aperture`: a domain of IOVAs below all the table it needs
    /// reaches, which the owner makes current in turn, and answer its id.
    /// Its place among the owner's is held before it is made, so a live
    /// owner's ends reach every domain made for it.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] on a unit that is not inside its master; the
    /// owner's refusal as a carve's, and [`Errno::DeviceOffline`] once it has
    /// ended; [`Errno::OutOfRange`] for an aperture holding no page;
    /// [`Errno::OutOfMemory`] where no place or id can be held for it, or the
    /// unit has no memory for it; and [`Errno::DeviceFault`] where the unit
    /// refused the domain.
    pub fn create_context(&self, node: u32, generation: u64, aperture: u64) -> Result<u32, Errno> {
        let (owner, integrated) = self.context_owner(node, generation)?;
        let unit = self
            .units
            .get(owner.identity.unit)
            .ok_or(Errno::DeviceOffline)?
            .unit;
        let refused = |err| match err {
            IommuError::Exhausted => Errno::OutOfMemory,
            IommuError::OutOfRange => Errno::OutOfRange,
            _ => Errno::DeviceFault,
        };
        let shape = integrated
            .domain_shape(Domain::unit_aperture(unit, aperture))
            .map_err(refused)?;
        let reserved = match &mut *owner.state.lock() {
            OwnerState::Live(contexts) => contexts.reserve(),
            OwnerState::Unadopted(err) => Err(crate::live_producer::dma_errno(*err)),
            OwnerState::Adopting | OwnerState::Revoked { .. } => Err(Errno::DeviceOffline),
        };
        let id = reserved?;
        let made = Domain::new(unit, &[], &[], shape.reach).map_err(refused);
        let mut state = owner.state.lock();
        let OwnerState::Live(contexts) = &mut *state else {
            // Its owner ended while it was made: let go once the lock is.
            drop(state);
            return Err(Errno::DeviceOffline);
        };
        match made {
            Ok(domain) => {
                contexts.add(id, domain);
                Ok(id)
            }
            Err(errno) => {
                contexts.unreserve();
                Err(errno)
            }
        }
    }

    /// End context `context` of `node`'s owner admitted as `generation`.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for the owner's first, which ends with it,
    /// before the owner is reached; [`Errno::NotSupported`] on a unit that is
    /// not inside its master; the owner's refusal as a carve's, and
    /// [`Errno::DeviceOffline`] once it has ended; [`Errno::NotFound`] for no
    /// such context; [`Errno::Busy`] for one current, mapping a carve, or
    /// perhaps walked after a switch that went unconfirmed; and
    /// [`Errno::DeviceFault`] where its unit could not confirm it gone: it
    /// then stays, and a later call ends it.
    pub fn destroy_context(&self, node: u32, generation: u64, context: u32) -> Result<(), Errno> {
        if context == FIRST_CONTEXT {
            return Err(Errno::PermissionDenied);
        }
        let (owner, _) = self.context_owner(node, generation)?;
        let ended = match &mut *owner.state.lock() {
            OwnerState::Live(contexts) => contexts.end(context),
            _ => Err(Errno::DeviceOffline),
        };
        self.drain_requested(owner.identity.unit);
        ended
    }

    /// Make context `context` of `node`'s owner admitted as `generation` the
    /// one its device's streams are translated through, and drain the faults
    /// the one before raised.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] on a unit that is not inside its master; the
    /// owner's refusal as a carve's, and [`Errno::DeviceOffline`] once it has
    /// ended; [`Errno::NotFound`] for no such context; [`Errno::OutOfMemory`]
    /// where the switch could not be recorded, the device untouched;
    /// [`Errno::Busy`] where another call switched again, or reset the
    /// device, before this switch was confirmed; and
    /// [`Errno::DeviceFault`] where the unit could not switch, or once the
    /// drain is done no longer translates the stream through the context —
    /// silenced by a storm among the faults that drain or another found: the
    /// device's memory traffic then stays stopped, and every switch is
    /// refused, until a reset.
    pub fn make_current(&self, node: u32, generation: u64, context: u32) -> Result<(), Errno> {
        let (owner, _) = self.context_owner(node, generation)?;
        let switched = match &mut *owner.state.lock() {
            OwnerState::Live(contexts) => contexts.make_current(context, &owner.streams),
            _ => Err(Errno::DeviceOffline),
        };
        self.drain_requested(owner.identity.unit);
        switched?;
        // Confirmed whatever this drain found: one on another call may have
        // silenced the stream since it was switched.
        let confirmed = match &mut *owner.state.lock() {
            OwnerState::Live(contexts) => contexts.confirm_current(context, &owner.streams),
            _ => Err(Errno::DeviceOffline),
        };
        confirmed
    }

    /// Cycle the reset of `node`'s device, which its owner admitted as
    /// `generation` asked for, bringing it back with no context current.
    ///
    /// # Errors
    ///
    /// [`Errno::NotSupported`] where no unit inside the device holds its
    /// reset; the owner's refusal as a carve's, and [`Errno::DeviceOffline`]
    /// once it has ended, the device left as its end held it; and
    /// [`Errno::DeviceFault`] where the device did not come back, held again.
    pub fn reset_master(&self, node: u32, generation: u64) -> Result<(), Errno> {
        let (owner, integrated) = self.context_owner(node, generation)?;
        let reset = match &mut *owner.state.lock() {
            OwnerState::Live(contexts) => {
                let reset = integrated.reset_master().map_err(|_| Errno::DeviceFault);
                // The reset blocked every stream, however the device came
                // back, so the bookkeeping follows it rather than gating it.
                contexts.release(&owner.streams).and(reset)
            }
            _ => Err(Errno::DeviceOffline),
        };
        // Ahead of the drain, so a storm it finds is published after.
        if reset.is_ok() {
            self.storm_lifted(node);
        }
        self.drain_requested(owner.identity.unit);
        reset
    }

    /// Withdraw the `Offline` a storm published on `node`, whose silence its
    /// new owner or its reset has ended. Only a node reading `Offline` is
    /// written: every write wakes the tree's waiters.
    fn storm_lifted(&self, node: u32) {
        let offline = self
            .tree
            .node(node)
            .ok()
            .flatten()
            .is_some_and(|node| node.fault_health() == FaultDomainState::Offline);
        if offline {
            let _ = self.tree.set_health(node, FaultDomainState::Healthy);
        }
    }

    /// End `owner`'s domains once, handing its streams back to their
    /// firmware domains, and answer whether the unit confirmed it. An end the
    /// unit could not confirm is audited, once for the owner.
    ///
    /// The device stops mastering before its domains are destroyed, so a
    /// transfer in flight is not faulted by its own revocation; only the
    /// live arm withdraws, so a second retirer cannot stop what a successor
    /// was since granted. The end is published only once every stream is
    /// back with firmware, so a successor that sees it never adopts a stream
    /// a restore is still attaching. What the end collected of a unit drained
    /// at its owner's requests is recorded then, laid at the device's door.
    fn retire(&self, owner: &Owner) -> bool {
        let mut state = owner.state.lock();
        let confirmed =
            match core::mem::replace(&mut *state, OwnerState::Revoked { confirmed: false }) {
                OwnerState::Live(contexts) => {
                    let requester = owner.identity.requester.as_slice();
                    if !self.keeps_any_firmware(owner.identity.unit, requester) {
                        if let Some(mastering) = self.mastering {
                            mastering.set(MasterTarget::Streams(requester), false, owner.master());
                        }
                    }
                    // Its device stops before its domains go.
                    if let Some(integrated) = self.integrated_unit(owner) {
                        integrated.hold_master();
                    }
                    contexts.destroy()
                }
                OwnerState::Adopting | OwnerState::Unadopted(_) => true,
                OwnerState::Revoked { confirmed } => {
                    *state = OwnerState::Revoked { confirmed };
                    return confirmed;
                }
            };
        for &stream in &owner.streams {
            self.restore_firmware(owner.identity.unit, stream);
        }
        *state = OwnerState::Revoked { confirmed };
        drop(state);
        if !confirmed && !owner.unconfirmed.swap(true, Ordering::Relaxed) {
            audit_unconfirmed(self.audit, owner.node, owner.generation);
        }
        self.drain_requested(owner.identity.unit);
        confirmed
    }

    /// Whether firmware keeps a window on `unit` for `stream`: it still
    /// masters it, so its function keeps its bus mastering.
    fn keeps_firmware(&self, unit: usize, stream: u32) -> bool {
        self.units[unit]
            .reserved
            .iter()
            .any(|window| window.stream() == stream)
    }

    fn keeps_any_firmware(&self, unit: usize, ranges: &[IommuStreams]) -> bool {
        self.units[unit]
            .reserved
            .iter()
            .any(|window| ranges.iter().any(|range| range.contains(window.stream())))
    }

    /// What `node`'s tree entry says of its DMA: one group, and every stream
    /// on that group's unit, the unit translating here. Anything else is not
    /// an identity a domain can be made for.
    fn identity_of(&self, node: u32) -> Result<Identity, DmaError> {
        let entry = self
            .tree
            .node(node)
            .ok()
            .flatten()
            .ok_or(DmaError::DeviceGone)?;
        let mut groups = entry
            .resources()
            .iter()
            .filter_map(|r| r.iommu_group().ok());
        let (Some(group), None) = (groups.next(), groups.next()) else {
            return Err(DmaError::Translation);
        };
        let unit = self.unit_index(group.unit()).ok_or(DmaError::Translation)?;
        let mut identity = Identity {
            unit,
            group: group.id(),
            requester: ArrayVec::new(),
            aliases: ArrayVec::new(),
            doorbells: ArrayVec::new(),
        };
        for resource in entry.resources() {
            if resource.kind() == Some(HwResourceKind::MsiDoorbell) {
                let window = resource
                    .doorbell_window()
                    .map_err(|_| DmaError::Translation)?;
                identity
                    .doorbells
                    .try_push(window)
                    .map_err(|_| DmaError::Translation)?;
                continue;
            }
            let (streams, into) = match resource.kind() {
                Some(HwResourceKind::IommuStream) => {
                    (resource.iommu_streams(), &mut identity.requester)
                }
                Some(HwResourceKind::IommuAlias) => {
                    (resource.iommu_aliases(), &mut identity.aliases)
                }
                _ => continue,
            };
            let streams = streams.map_err(|_| DmaError::Translation)?;
            if streams.unit() != group.unit() || into.try_push(streams).is_err() {
                return Err(DmaError::Translation);
            }
        }
        if identity.requester.is_empty() {
            return Err(DmaError::Translation);
        }
        Ok(identity)
    }

    /// The firmware windows `unit` keeps for any of `streams`, for the
    /// access firmware allows in each.
    fn windows(&self, unit: usize, streams: &[u32]) -> Result<Vec<IdentityWindow>, IommuError> {
        let reserved = &self.units[unit].reserved;
        let mut windows = Vec::new();
        windows
            .try_reserve(reserved.len())
            .map_err(|_| IommuError::Exhausted)?;
        windows.extend(
            reserved
                .iter()
                .filter(|window| streams.binary_search(&window.stream()).is_ok())
                .map(|window| IdentityWindow {
                    range: window.base()..window.base() + window.len(),
                    access: match window.access() {
                        ReservedAccess::Read => Access::READ,
                        ReservedAccess::Write => Access::WRITE,
                        ReservedAccess::ReadWrite => Access::READ_WRITE,
                    },
                }),
        );
        Ok(windows)
    }

    /// What unit `unit` claims for any of `streams`: IOVAs a domain
    /// translating them hands out none of.
    fn claimed(&self, unit: usize, streams: &[u32]) -> Result<Vec<Range<u64>>, IommuError> {
        let mut claimed = Vec::new();
        let mut room = true;
        for &stream in streams {
            self.units[unit].unit.reserved_iova(stream, &mut |range| {
                room &= claimed.try_reserve(1).is_ok();
                if room {
                    claimed.push(range);
                }
            })?;
        }
        if room {
            Ok(claimed)
        } else {
            Err(IommuError::Exhausted)
        }
    }

    /// Give `stream` a firmware domain again if firmware keeps a window for
    /// it and it has none. A stream that cannot have one stays blocked. The
    /// unit's waits run outside the firmware lock; a stream two restorers
    /// race for is attached by one, and the other's domain is dropped.
    fn restore_firmware(&self, unit: usize, stream: u32) {
        if self.firmware.lock().contains_key(&(unit, stream)) {
            return;
        }
        let Ok(windows) = self.windows(unit, &[stream]) else {
            return;
        };
        if windows.is_empty() {
            return;
        }
        let Ok(claimed) = self.claimed(unit, &[stream]) else {
            return;
        };
        let Ok(mut domain) = Domain::new(self.units[unit].unit, &windows, &claimed, u64::MAX)
        else {
            return;
        };
        if domain.attach(stream).is_ok() {
            let mut firmware = self.firmware.lock();
            if firmware.try_reserve(1).is_ok() && !firmware.contains_key(&(unit, stream)) {
                let _ = firmware.try_insert((unit, stream), domain);
            }
        }
    }

    /// Whether the group `holder` holds is free for an owner of `node`
    /// admitted as `generation`: its owner ended, and the unit confirmed it.
    /// Waits for an adoption or an end in flight, holding nothing else.
    fn free(&self, holder: &Owner, node: u32, generation: u64) -> Result<(), DmaError> {
        match &*holder.state.lock() {
            OwnerState::Revoked { confirmed: true } | OwnerState::Unadopted(_) => return Ok(()),
            OwnerState::Revoked { confirmed: false } => return Err(DmaError::Translation),
            OwnerState::Live(_) | OwnerState::Adopting => {}
        }
        if holder.generation == KERNEL_OWNER {
            return Err(DmaError::KernelOwned);
        }
        // Written once the holder's lock is let go, so a refusal never holds
        // up the live owner's maps and unmaps.
        if holder.refused.swap(generation, Ordering::Relaxed) != generation {
            audit_group_refused(self.audit, node, generation, holder);
        }
        Err(DmaError::GroupBusy)
    }

    /// The domain of `node`'s owner admitted as `generation`, created and
    /// attached at the owner's first carve.
    fn owner(&self, node: u32, generation: u64) -> Result<Arc<Owner>, DmaError> {
        loop {
            let predecessor = {
                let owners = self.owners.lock();
                match owners.nodes.get(&node) {
                    Some(existing) if existing.generation == generation => {
                        return Ok(Arc::clone(existing));
                    }
                    Some(existing) if existing.generation == KERNEL_OWNER => {
                        return Err(DmaError::KernelOwned);
                    }
                    Some(existing) if existing.generation > generation => {
                        return Err(DmaError::DeviceGone);
                    }
                    other => other.cloned(),
                }
            };
            // An earlier owner's end precedes any carve of a later one, and a
            // group whose end was not confirmed takes no successor.
            if predecessor.as_ref().is_some_and(|p| !self.retire(p)) {
                return Err(DmaError::Translation);
            }
            let identity = self.identity_of(node)?;
            let streams = identity.streams()?;
            let holder = self
                .owners
                .lock()
                .groups
                .get(&identity.group_key())
                .cloned();
            if let Some(holder) = holder.as_ref().filter(|holder| holder.node != node) {
                self.free(holder, node, generation)?;
            }
            let owner = Arc::new(Owner {
                generation,
                node,
                identity,
                streams,
                epoch: self.mastering.map_or(0, |mastering| mastering.begin()),
                state: SpinLock::new(OwnerState::Adopting),
                unconfirmed: AtomicBool::new(false),
                refused: AtomicU64::new(NONE_REFUSED),
            });
            let mut state = owner.state.lock();
            let published = {
                let mut owners = self.owners.lock();
                // Checked under the lock `forget` takes after a removal, so
                // a node that left once `identity_of` saw it is never
                // attached: either `forget` finds this owner, or this finds
                // it gone.
                if !self.tree.is_live(node) {
                    return Err(DmaError::DeviceGone);
                }
                owners.publish(&owner, predecessor.as_ref(), holder.as_ref())?
            };
            if !published {
                continue;
            }
            // Room for its contexts is had before any firmware domain is given
            // up, so nothing after the adoption can fail and leave a stream
            // without its firmware windows.
            let adopted = Contexts::room().and_then(|room| {
                self.adopt(
                    owner.identity.unit,
                    &owner.streams,
                    owner.identity.doorbells.as_slice(),
                )
                .map(|domain| Contexts::first(room, domain))
            });
            match adopted {
                Ok(contexts) => {
                    self.owners.lock().attached(&owner);
                    *state = OwnerState::Live(contexts);
                    self.storm_lifted(node);
                }
                Err(err) => {
                    *state = OwnerState::Unadopted(err);
                    drop(state);
                    self.owners.lock().restore(&owner, predecessor, holder);
                    return Err(err);
                }
            }
            // Made under the owner's lock, so its withdrawal can never land
            // ahead of it.
            if let Some(mastering) = self.mastering {
                mastering.set(
                    MasterTarget::Streams(owner.identity.requester.as_slice()),
                    true,
                    owner.master(),
                );
            }
            drop(state);
            return Ok(owner);
        }
    }

    /// A domain translating `streams` and holding the firmware windows they
    /// keep and `doorbells`, their firmware domains given up for it. Nothing
    /// of the carve that asked is mapped yet, so a failure leaves no memory
    /// unconfirmed, and every stream it leaves blocked gets its firmware
    /// domain back.
    fn adopt(
        &self,
        unit: usize,
        streams: &[u32],
        doorbells: &[Range<u64>],
    ) -> Result<Domain<'static>, DmaError> {
        let adopted = self.windows(unit, streams).and_then(|mut windows| {
            let mut claimed = self.claimed(unit, streams)?;
            claimed
                .try_reserve(self.peers.len())
                .map_err(|_| IommuError::Exhausted)?;
            claimed.extend_from_slice(&self.peers);
            let intercepted = self.units[unit].unit.message_files().is_some();
            if intercepted {
                // The unit takes a write to the doorbell as a message, so the
                // domain only keeps the page clear of carves.
                claimed
                    .try_reserve(doorbells.len())
                    .map_err(|_| IommuError::Exhausted)?;
                claimed.extend_from_slice(doorbells);
            } else {
                // A doorbell takes writes alone, read access coming with it
                // only where the unit's tables cannot leave it out.
                let access = if self.units[unit].unit.profile().write_only {
                    Access::WRITE
                } else {
                    Access::READ_WRITE
                };
                windows
                    .try_reserve(doorbells.len())
                    .map_err(|_| IommuError::Exhausted)?;
                windows.extend(doorbells.iter().map(|range| IdentityWindow {
                    range: range.clone(),
                    access,
                }));
            }
            for &stream in streams {
                let firmware = self.firmware.lock().remove(&(unit, stream));
                if let Some(domain) = firmware {
                    domain.destroy().map_err(|(_, err)| err)?;
                }
            }
            let mut domain =
                Domain::new(self.units[unit].unit, &windows, &claimed, FIRST_APERTURE)?;
            let mut attached = false;
            for &stream in streams {
                match domain.attach(stream) {
                    Ok(()) => attached = true,
                    Err(IommuError::NoEndpoint) => {}
                    Err(err) => return Err(err),
                }
            }
            // A node none of whose streams the unit has is not behind it, and
            // its carves' addresses would be taken as physical.
            if attached {
                Ok(domain)
            } else {
                Err(IommuError::NoEndpoint)
            }
        });
        adopted.map_err(|err| {
            for &stream in streams {
                self.restore_firmware(unit, stream);
            }
            match err {
                IommuError::Exhausted => DmaError::Alloc(AllocError::OutOfMemory),
                _ => DmaError::Translation,
            }
        })
    }
}

/// Record that a translation `node`'s owner admitted as `generation` held
/// could not be confirmed gone, so what it reached is kept for good.
pub(crate) fn audit_unconfirmed(audit: &(dyn Sink + Sync), node: u32, generation: u64) {
    emit(
        audit,
        Level::Error,
        AuditEvent::DmaTranslationUnconfirmed,
        &[
            Field {
                key: "node",
                value: FieldValue::UnsignedInt(u64::from(node)),
            },
            Field {
                key: "generation",
                value: FieldValue::UnsignedInt(generation),
            },
        ],
    );
}

/// The DMA translation units a malformed firmware table described: the
/// family it describes, and whether the PCI functions it would have described
/// were withheld or, by the administrator's choice, published untranslated.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MalformedUnits {
    /// The family the table describes units of.
    pub family: DmaUnitFamily,
    /// The functions were published untranslated, their DMA unconfined.
    pub unconfined: bool,
}

impl MalformedUnits {
    /// The units' one listing: under the tree's root, which is all a
    /// malformed table leaves to name them by.
    #[must_use]
    pub const fn record(self) -> DmaUnitRecord {
        DmaUnitRecord {
            node: tairix_abi::hwtree::HW_NODE_ROOT_ID,
            family: self.family,
            state: if self.unconfined {
                DmaUnitState::Unconfined
            } else {
                DmaUnitState::Withheld
            },
            faults: DmaFaultSignal::None,
            tables: DmaTables::None,
            owners: 0,
            firmware_streams: 0,
            faults_recorded: 0,
            faults_dropped: 0,
            streams_silenced: 0,
        }
    }

    /// Record what the table came to on `audit`.
    pub fn audit(self, audit: &(dyn Sink + Sync)) {
        let record = self.record();
        emit(
            audit,
            if self.unconfined {
                Level::Error
            } else {
                Level::Warn
            },
            AuditEvent::DmaUnitsMalformed,
            &[
                Field {
                    key: "family",
                    value: FieldValue::Str(record.family.name()),
                },
                Field {
                    key: "outcome",
                    value: FieldValue::Str(record.state.name()),
                },
            ],
        );
    }
}

/// Record that `node`'s owner admitted as `generation` was refused its first
/// carve: `holder`, another node's owner, holds their isolation group.
fn audit_group_refused(audit: &(dyn Sink + Sync), node: u32, generation: u64, holder: &Owner) {
    emit(
        audit,
        Level::Warn,
        AuditEvent::DmaGroupRefused,
        &[
            Field {
                key: "node",
                value: FieldValue::UnsignedInt(u64::from(node)),
            },
            Field {
                key: "generation",
                value: FieldValue::UnsignedInt(generation),
            },
            Field {
                key: "group",
                value: FieldValue::UnsignedInt(u64::from(holder.identity.group)),
            },
            Field {
                key: "holder",
                value: FieldValue::UnsignedInt(u64::from(holder.node)),
            },
        ],
    );
}

impl Translation {
    /// Audit `result` if it is `owner`'s first carve the unit could not
    /// confirm.
    fn note<T>(
        &self,
        node: u32,
        owner: &Owner,
        result: Result<T, DmaError>,
    ) -> Result<T, DmaError> {
        if result
            .as_ref()
            .is_err_and(|err| *err == DmaError::Unconfirmed)
            && !owner.unconfirmed.swap(true, Ordering::Relaxed)
        {
            audit_unconfirmed(self.audit, node, owner.generation);
        }
        result
    }
}

fn stream_ids(streams: IommuStreams) -> core::ops::RangeInclusive<u32> {
    streams.first()..=streams.first() + (streams.count() - 1)
}

fn dma_error(err: IommuError) -> DmaError {
    match err {
        IommuError::Exhausted => DmaError::Alloc(AllocError::OutOfMemory),
        IommuError::OutOfRange => DmaError::OutOfReach,
        IommuError::Unconfirmed => DmaError::Unconfirmed,
        _ => DmaError::Translation,
    }
}

impl Translation {
    /// Up to `max` packed [`DmaUnitRecord`]s from the `first`th: the units
    /// translating, in discovery order, then those stranded.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the page cannot be built.
    pub fn unit_records(&self, first: u64, max: usize) -> Result<Vec<u8>, Errno> {
        let per_unit = || {
            let mut counts = Vec::new();
            counts
                .try_reserve_exact(self.units.len())
                .map_err(|_| Errno::OutOfMemory)?;
            counts.resize(self.units.len(), 0_usize);
            Ok::<_, Errno>(counts)
        };
        let mut live = per_unit()?;
        let mut kept = per_unit()?;
        // Each owner's state is read with no other lock held, as an adoption
        // takes the firmware domains under it.
        for owner in self.owner_snapshot()? {
            if matches!(*owner.state.lock(), OwnerState::Live(_)) {
                if let Some(count) = live.get_mut(owner.identity.unit) {
                    *count += 1;
                }
            }
        }
        for &(unit, _) in self.firmware.lock().keys() {
            if let Some(count) = kept.get_mut(unit) {
                *count += 1;
            }
        }
        let translating =
            self.units
                .iter()
                .zip(live.iter().zip(&kept))
                .map(|(unit, (&owners, &firmware))| Listed::Translating {
                    unit,
                    owners,
                    firmware,
                });
        let listed = translating.chain(self.stranded.iter().map(Listed::Stranded));
        pack(listed, first, max, |entry| {
            match entry {
                Listed::Translating {
                    unit,
                    owners,
                    firmware,
                } => DmaUnitRecord {
                    node: unit.node,
                    family: unit.family,
                    state: DmaUnitState::Translating,
                    faults: match unit.faults {
                        _ if !unit.counts.heard() => DmaFaultSignal::Unheard,
                        FaultSignal::Wired(_) => DmaFaultSignal::Wired,
                        FaultSignal::Message => DmaFaultSignal::Message,
                        FaultSignal::Unheard => DmaFaultSignal::Unheard,
                        FaultSignal::Requests => DmaFaultSignal::Requests,
                    },
                    tables: match unit.unit.profile().tables {
                        Tables::Walked(Stage::First) => DmaTables::FirstStage,
                        Tables::Walked(Stage::Second) => DmaTables::SecondStage,
                        Tables::Kept => DmaTables::Kept,
                    },
                    owners: u32::try_from(owners).unwrap_or(u32::MAX),
                    firmware_streams: u32::try_from(firmware).unwrap_or(u32::MAX),
                    faults_recorded: unit.counts.recorded.load(Ordering::Relaxed),
                    faults_dropped: unit.counts.dropped.load(Ordering::Relaxed),
                    streams_silenced: unit.counts.silenced.load(Ordering::Relaxed),
                },
                Listed::Stranded(stranded) => DmaUnitRecord {
                    node: stranded.node,
                    family: stranded.family,
                    state: match stranded.refusal {
                        Refusal::Unmatched => DmaUnitState::Unmatched,
                        Refusal::NoRegisters => DmaUnitState::NoRegisters,
                        Refusal::NoDmaWindow => DmaUnitState::NoDmaWindow,
                        Refusal::Unsnooped => DmaUnitState::Unsnooped,
                        Refusal::NoWidth => DmaUnitState::NoWidth,
                        Refusal::Unit(_) => DmaUnitState::Failed,
                        Refusal::Unheld => DmaUnitState::Unheld,
                    },
                    faults: DmaFaultSignal::None,
                    tables: DmaTables::None,
                    owners: 0,
                    firmware_streams: 0,
                    faults_recorded: 0,
                    faults_dropped: 0,
                    streams_silenced: 0,
                },
            }
            .to_le_bytes()
        })
    }

    /// Up to `max` packed [`DmaGroupRecord`]s from the `first`th, ascending
    /// by unit node and group: each group an owner has taken, and its holder.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the page cannot be built.
    pub fn group_records(&self, first: u64, max: usize) -> Result<Vec<u8>, Errno> {
        let mut groups = Vec::new();
        {
            let owners = self.owners.lock();
            groups
                .try_reserve_exact(owners.groups.len())
                .map_err(|_| Errno::OutOfMemory)?;
            groups.extend(owners.groups.iter().filter_map(|(&(unit, group), owner)| {
                Some((self.units.get(unit)?.node, group, Arc::clone(owner)))
            }));
        }
        groups.sort_unstable_by_key(|&(unit, group, _)| (unit, group));
        pack(groups.iter(), first, max, |(unit, group, owner)| {
            DmaGroupRecord {
                unit: *unit,
                group: *group,
                holder: owner.node,
                state: owner.state.lock().standing(),
                generation: owner.generation,
            }
            .to_le_bytes()
        })
    }

    /// Up to `max` packed [`DmaNodeRecord`]s from the `first`th, ascending
    /// by node: each node a unit translates for an owner.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the page cannot be built.
    pub fn node_records(&self, first: u64, max: usize) -> Result<Vec<u8>, Errno> {
        let mut owners = self.owner_snapshot()?;
        owners.sort_unstable_by_key(|owner| owner.node);
        let translated = owners
            .iter()
            .filter_map(|owner| Some((owner, self.units.get(owner.identity.unit)?.node)));
        pack(translated, first, max, |(owner, unit)| {
            let state = owner.state.lock();
            let (mappings, mapped_bytes) = match &*state {
                OwnerState::Live(contexts) => {
                    let (mappings, bytes) = contexts.mapped();
                    (u32::try_from(mappings).unwrap_or(u32::MAX), bytes)
                }
                _ => (0, 0),
            };
            DmaNodeRecord {
                node: owner.node,
                unit,
                group: owner.identity.group,
                state: state.standing(),
                streams: u16::try_from(owner.streams.len()).unwrap_or(u16::MAX),
                generation: owner.generation,
                mappings,
                mapped_bytes,
            }
            .to_le_bytes()
        })
    }

    /// Every node's latest owner, taken out from under the owners' lock so
    /// each owner's own state is read without it.
    fn owner_snapshot(&self) -> Result<Vec<Arc<Owner>>, Errno> {
        let owners = self.owners.lock();
        let mut snapshot = Vec::new();
        snapshot
            .try_reserve_exact(owners.nodes.len())
            .map_err(|_| Errno::OutOfMemory)?;
        snapshot.extend(owners.nodes.values().cloned());
        Ok(snapshot)
    }
}

impl OwnerState {
    /// Where the owner stands, as an administrator reads it.
    const fn standing(&self) -> DmaOwnerState {
        match self {
            Self::Adopting => DmaOwnerState::Adopting,
            Self::Live(_) => DmaOwnerState::Live,
            Self::Unadopted(_) => DmaOwnerState::Unadopted,
            Self::Revoked { confirmed: true } => DmaOwnerState::Ended,
            Self::Revoked { confirmed: false } => DmaOwnerState::Unconfirmed,
        }
    }
}

/// A unit as the administrator's listing reads it.
enum Listed<'t> {
    /// Translating, with how many live owners and firmware streams it has.
    Translating {
        unit: &'t Unit,
        owners: usize,
        firmware: usize,
    },
    Stranded(&'t Stranded),
}

/// Up to `max` of `items` from the `first`th, packed end to end, each
/// encoded only once it is in the page.
fn pack<T, const N: usize>(
    items: impl Iterator<Item = T>,
    first: u64,
    max: usize,
    mut encode: impl FnMut(T) -> [u8; N],
) -> Result<Vec<u8>, Errno> {
    let skip = usize::try_from(first).unwrap_or(usize::MAX);
    let page = items.skip(skip).take(max);
    let mut out = Vec::new();
    let held = page.size_hint().1.unwrap_or(max);
    out.try_reserve_exact(held.saturating_mul(N))
        .map_err(|_| Errno::OutOfMemory)?;
    for item in page {
        out.try_reserve(N).map_err(|_| Errno::OutOfMemory)?;
        out.extend_from_slice(&encode(item));
    }
    Ok(out)
}

// A frame block's order is the order of the I/O pages it maps as.
const _: () = assert!(tairix_kernel_mem::PAGE_SIZE as u64 == tairix_kernel_iommu_api::IO_PAGE_SIZE);

impl DeviceTranslation for Translation {
    fn map(
        &self,
        node: u32,
        generation: u64,
        context: u32,
        blocks: &[FrameBlock],
        limit: u64,
        access: tairix_abi::driver::DmaAccess,
    ) -> Result<u64, DmaError> {
        let mut runs = SmallVec::<FrameRun, 1>::try_with_capacity(blocks.len())
            .map_err(|_| DmaError::Alloc(AllocError::OutOfMemory))?;
        for block in blocks {
            // Room for every block was had above.
            let _ = runs.try_push(FrameRun {
                phys: block.frame.start().as_u64(),
                order: block.order,
            });
        }
        let owner = self.owner(node, generation)?;
        let mut state = owner.state.lock();
        let result = match &mut *state {
            OwnerState::Live(contexts) => contexts
                .domain(context)
                .ok_or(DmaError::DeviceGone)
                .and_then(|domain| domain.map(&runs, limit, access.into()).map_err(dma_error)),
            OwnerState::Unadopted(err) => Err(*err),
            OwnerState::Adopting | OwnerState::Revoked { .. } => Err(DmaError::DeviceGone),
        };
        drop(state);
        self.note(node, &owner, result)
    }

    fn unmap(&self, node: u32, generation: u64, context: u32, iova: u64) -> Result<(), DmaError> {
        let owner = self.owners.lock().nodes.get(&node).cloned();
        // Any other generation was retired and confirmed: one that was not
        // would still be the node's owner.
        let Some(owner) = owner.filter(|owner| owner.generation == generation) else {
            return Ok(());
        };
        let mut state = owner.state.lock();
        let result = match &mut *state {
            // A context ends only once it maps nothing, and a block the domain
            // never handed out was never reachable.
            OwnerState::Live(contexts) => {
                match contexts.domain(context).map(|domain| domain.unmap(iova)) {
                    None | Some(Ok(()) | Err(IommuError::NotMapped)) => Ok(()),
                    Some(Err(_)) => Err(DmaError::Unconfirmed),
                }
            }
            OwnerState::Revoked { confirmed: true } | OwnerState::Unadopted(_) => Ok(()),
            OwnerState::Adopting | OwnerState::Revoked { confirmed: false } => {
                Err(DmaError::Unconfirmed)
            }
        };
        drop(state);
        self.drain_requested(owner.identity.unit);
        self.note(node, &owner, result)
    }

    fn defer_free(
        &self,
        node: u32,
        generation: u64,
        context: u32,
        iova: u64,
        blocks: &mut Chunks,
    ) -> Result<bool, DmaError> {
        let owner = self.owners.lock().nodes.get(&node).cloned();
        // Another generation's carves were confirmed gone with its end.
        match owner.filter(|owner| owner.generation == generation) {
            Some(owner) => self.defer(node, &owner, context, iova, blocks),
            None => Ok(false),
        }
    }

    fn end(&self, node: u32, generation: u64) {
        self.revoke(node, generation);
    }
}

impl DmaCustody for Translation {
    fn reserve(&self, node: u32) -> Result<(), DmaError> {
        if self.tree.is_live(node) {
            Ok(())
        } else {
            Err(DmaError::DeviceGone)
        }
    }

    fn unreserve(&self, _node: u32) {}

    /// Keeps the frames for good: nothing after an unconfirmed end can prove
    /// the device lost them.
    fn hold(&self, _node: u32, _generation: u64, _block: FrameBlock) {}
}

#[cfg(test)]
mod tests;
