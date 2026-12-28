extern crate std;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::blkio::FaultDomainState;
use tairix_abi::driver::DmaAccess;
use tairix_abi::{
    DmaCoherence, Errno, HwDeviceClass, HwResource, IommuGroup, MsiAllocation, HW_NODE_ROOT_ID,
};
use tairix_kernel_iommu_api::conformance::TranslationProbe;
use tairix_kernel_iommu_api::model::{Behaviour, ModelUnit};
use tairix_kernel_iommu_api::{
    Access, DomainId, Fault, FaultBudget, FaultLimits, Notice, UnitProfile,
};
use tairix_kernel_irq::{IrqController, IrqTable, MaskError};
use tairix_kernel_mem::{Frame, FrameBlock, PhysAddr};

use super::*;
use crate::audit::AuditEvent;
use crate::devres::KernelMsiFacility;
use crate::hwtree::HwNodeLiveness;
use crate::test_sink::{with_log_level, CapturedEvent, TestSink};

/// A tree holding the nodes a test put in it, and the health it was told.
struct Tree {
    nodes: SpinLock<Vec<HwNode>>,
    health: SpinLock<Vec<(u32, FaultDomainState)>>,
    /// The next lookup that finds its node removes it, as a removal racing
    /// the caller would.
    vanish: core::sync::atomic::AtomicBool,
}

impl Tree {
    const fn new() -> Self {
        Self {
            nodes: SpinLock::new(Vec::new()),
            health: SpinLock::new(Vec::new()),
            vanish: core::sync::atomic::AtomicBool::new(false),
        }
    }

    fn add(&self, node: &HwNode) {
        self.nodes.lock().push(*node);
    }

    fn drop_node(&self, id: u32) {
        self.nodes.lock().retain(|node| node.id() != id);
    }

    fn health_of(&self, id: u32) -> Option<FaultDomainState> {
        self.health
            .lock()
            .iter()
            .rev()
            .find(|(node, _)| *node == id)
            .map(|(_, health)| *health)
    }
}

impl HwNodeLiveness for Tree {
    fn is_live(&self, node_id: u32) -> bool {
        self.nodes.lock().iter().any(|node| node.id() == node_id)
    }
}

impl HwTreeSource for Tree {
    fn generation(&self) -> Result<u64, Errno> {
        Ok(1)
    }

    fn snapshot(&self) -> Result<Vec<u8>, Errno> {
        Err(Errno::NotImplemented)
    }

    fn publish(&self, _parent_id: u32, _node: HwNode) -> Result<u32, Errno> {
        Err(Errno::NotImplemented)
    }

    fn remove(&self, _parent_id: u32, _node_id: u32) -> Result<Vec<u32>, Errno> {
        Err(Errno::NotImplemented)
    }

    fn node_endpoints(
        &self,
        _parent_id: u32,
        _node_id: u32,
    ) -> Result<crate::hwtree::NodeEndpoints, Errno> {
        Err(Errno::NotImplemented)
    }

    fn set_health(&self, node_id: u32, health: FaultDomainState) -> Result<(), Errno> {
        self.nodes
            .lock()
            .iter_mut()
            .find(|node| node.id() == node_id)
            .ok_or(Errno::NotFound)?
            .set_fault_health(health);
        self.health.lock().push((node_id, health));
        Ok(())
    }

    fn node(&self, node_id: u32) -> Result<Option<HwNode>, Errno> {
        let mut nodes = self.nodes.lock();
        let found = nodes.iter().find(|node| node.id() == node_id).copied();
        if found.is_some()
            && self
                .vanish
                .swap(false, core::sync::atomic::Ordering::Relaxed)
        {
            nodes.retain(|node| node.id() != node_id);
        }
        Ok(found)
    }

    fn for_each_node(&self, visit: &mut dyn FnMut(&HwNode)) -> Result<(), Errno> {
        self.nodes.lock().iter().for_each(visit);
        Ok(())
    }

    fn settle(&self, _node_id: u32) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn mark_key_source(&self, _node_id: u32) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }
}

/// A reference unit, its frames and a tree, in statics of this expansion's
/// own: the facility holds all three for the kernel's life. `frames` hands
/// the frames back too.
macro_rules! rig {
    ($behaviour:expr) => {{
        let (unit, tree, _) = rig!(frames $behaviour);
        (unit, tree)
    }};
    (frames $behaviour:expr) => {{
        static FRAMES: tairix_kernel_iommu_api::hostmem::HostFrames =
            tairix_kernel_iommu_api::hostmem::HostFrames::new(0x1_0000_0000);
        static UNIT: ModelUnit<'static> = ModelUnit::new(&FRAMES, $behaviour);
        static TREE: Tree = Tree::new();
        (&UNIT, &TREE, &FRAMES)
    }};
}

const UNIT_NODE: u32 = 100;
const DEVICE: u32 = 7;
const STREAM: u32 = 0x0010;
const PAGE: u64 = 0x1000;

/// A node mastering DMA as `stream`, alone in a group of its own.
fn device_node(id: u32, stream: u32) -> HwNode {
    grouped(id, stream, stream)
}

/// A node mastering DMA as `stream`, in group `group`.
fn grouped(id: u32, stream: u32, group: u32) -> HwNode {
    let mut node = HwNode::new(id, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
    node.push_resource(HwResource::iommu_stream(
        IommuStreams::new(UNIT_NODE, stream, 1).unwrap(),
    ))
    .unwrap();
    node.push_resource(HwResource::iommu_group_member(IommuGroup::new(
        UNIT_NODE, group,
    )))
    .unwrap();
    node
}

const REGISTERS: Range<u64> = 0xFED9_0000..0xFED9_1000;

fn unit(model: &'static ModelUnit<'static>, reserved: Vec<IommuReservedWindow>) -> Unit {
    Unit {
        node: UNIT_NODE,
        unit: model,
        reserved,
        faults: FaultSignal::Message,
        family: DmaUnitFamily::Vtd,
        counts: FaultCounts::default(),
        requested: RequestedFaults::default(),
    }
}

fn block(phys: u64) -> FrameBlock {
    FrameBlock {
        frame: Frame::containing(PhysAddr::new(phys)),
        order: 0,
    }
}

fn started(
    model: &'static ModelUnit<'static>,
    tree: &'static Tree,
    reserved: Vec<IommuReservedWindow>,
) -> Translation {
    started_with(model, tree, reserved, None, audit_sink())
}

/// [`started`], its owners' functions mastering through `port`, audited to
/// `audit`.
fn started_with(
    model: &'static ModelUnit<'static>,
    tree: &'static Tree,
    reserved: Vec<IommuReservedWindow>,
    port: Option<&'static Port>,
    audit: &'static TestSink,
) -> Translation {
    tree.add(&device_node(DEVICE, STREAM));
    let mastering = port.map(|port| Mastering::new(port, audit));
    let (translation, outcomes) = Translation::started(
        vec![unit(model, reserved)],
        vec![REGISTERS],
        tree,
        audit,
        mastering,
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Translating(
                Quiesced::default(),
                tairix_kernel_iommu_api::Tables::Walked(tairix_kernel_iommu_api::Stage::Second),
            )
        )]
    );
    translation
}

/// A port that records each mastering change with the domain its stream was
/// attached to at that moment, and answers that it changed; and the
/// functions behind the unit it reports mastering at take-over.
struct Port {
    model: &'static ModelUnit<'static>,
    calls: SpinLock<Vec<MasterCall>>,
    epochs: core::sync::atomic::AtomicU64,
    mastering_at_take_over: Vec<u32>,
}

/// What a change named: a node, or the requester streams of an owner.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Named {
    Node(u32),
    Streams(Vec<IommuStreams>),
}

/// A change a port was asked for: what it named, the state asked, the domain
/// then holding [`STREAM`], and the owner's epoch.
type MasterCall = (Named, bool, Option<DomainId>, u64);

impl Port {
    fn new(model: &'static ModelUnit<'static>, mastering_at_take_over: Vec<u32>) -> &'static Self {
        crate::forever(Box::new(Self {
            model,
            calls: SpinLock::new(Vec::new()),
            epochs: core::sync::atomic::AtomicU64::new(1),
            mastering_at_take_over,
        }))
    }

    fn calls(&self) -> Vec<MasterCall> {
        self.calls.lock().clone()
    }
}

impl BusMastering for Port {
    fn begin(&self) -> u64 {
        self.epochs
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed)
    }

    fn set_mastering(
        &self,
        target: MasterTarget<'_>,
        master: bool,
        epoch: u64,
        report: &mut dyn FnMut(MasterChange),
    ) {
        let named = match target {
            MasterTarget::Node(node) => Named::Node(node),
            MasterTarget::Streams(streams) => Named::Streams(streams.to_vec()),
        };
        self.calls
            .lock()
            .push((named, master, self.model.attached(STREAM), epoch));
        report(MasterChange {
            changed: true,
            refused: false,
        });
    }

    fn quiesce(&self, unit: u32, keeps: &dyn Fn(u32) -> bool) -> Quiesced {
        if unit != UNIT_NODE {
            return Quiesced::default();
        }
        Quiesced {
            stopped: self
                .mastering_at_take_over
                .iter()
                .filter(|&&stream| !keeps(stream))
                .count(),
            refused: 0,
        }
    }

    fn set_wired_interrupt(&self, _node: u32, _raise: bool) {}
}

fn streams(stream: u32) -> Named {
    Named::Streams(vec![IommuStreams::new(UNIT_NODE, stream, 1).unwrap()])
}

#[test]
fn a_node_naming_a_stream_on_a_started_unit_is_translated() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert!(model.enabled());
    assert_eq!(translation.units(), 1);
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Translated {
            output_limit: model.profile().reach.output_limit(),
            inside: false
        }
    );
    tree.add(&HwNode::new(8, HW_NODE_ROOT_ID, HwDeviceClass::Network));
    assert_eq!(
        translation.dma_path(8),
        DmaPath::Untranslated,
        "a node naming no stream"
    );
    assert_eq!(
        translation.dma_path(9),
        DmaPath::Stranded { unit: None },
        "a node the tree does not hold masters nothing"
    );
    assert!(!translation.strands());
}

#[test]
fn a_carve_is_reachable_through_its_owner_s_domain_alone() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert_eq!(
        model.access(STREAM, 0x4000, false),
        None,
        "blocked until owned"
    );
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(STREAM, iova + 8, true), Some(0x8000_0008));
    assert_eq!(model.access(0x0018, iova, true), None, "another stream");
    assert_ne!(
        iova, 0x8000_0000,
        "the device is handed an IOVA, not the frame"
    );
}

/// A carve its device may only read is mapped so: what it runs from cannot
/// be rewritten by what it runs.
#[test]
fn a_read_only_carve_is_read_and_never_written() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::Read)
        .unwrap();
    assert_eq!(model.access(STREAM, iova + 8, false), Some(0x8000_0008));
    assert_eq!(model.access(STREAM, iova + 8, true), None, "written");
}

/// No carve is handed an IOVA a PCI segment decodes, where its device's DMA
/// could reach a peer before the unit sees it: a device reaching 4 GiB, whose
/// carve would otherwise land in the window below that line, lands below it.
#[test]
fn no_carve_lands_where_a_pci_segment_decodes() {
    let window = 0xC000_0000..0x1_0000_0000;
    let (model, tree) = rig!(Behaviour::Correct);
    let free = started(model, tree, Vec::new());
    let iova = free
        .map(
            DEVICE,
            1,
            0,
            &[block(0x8000_0000)],
            1 << 32,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert!(
        window.contains(&iova),
        "{iova:#x}: what the window keeps out"
    );
    let (model, tree) = rig!(Behaviour::Correct);
    let avoiding = started(model, tree, Vec::new()).avoiding(vec![
        0xFFF0_0000..0xFFFF_F800,
        0xC000_0010..0xD000_0000,
        0xD000_0000..0xFFF1_0000,
    ]);
    let iova = avoiding
        .map(
            DEVICE,
            1,
            0,
            &[block(0x8000_0000)],
            1 << 32,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert!(iova + 0x1000 <= window.start, "{iova:#x}");
    assert_eq!(avoiding.peers, [window], "widened to pages and joined");
}

/// A carve of several blocks, largest first, is one IOVA run its device
/// reaches end to end, and its unmap takes all of it.
#[test]
fn a_carve_of_several_blocks_is_one_run_of_its_domain() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let large = FrameBlock {
        frame: Frame::containing(PhysAddr::new(0x8000_0000)),
        order: 1,
    };
    let iova = translation
        .map(
            DEVICE,
            1,
            0,
            &[large, block(0x9000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(model.access(STREAM, iova + 8, true), Some(0x8000_0008));
    assert_eq!(model.access(STREAM, iova + 0x1008, true), Some(0x8000_1008));
    assert_eq!(
        model.access(STREAM, iova + 0x2008, true),
        Some(0x9000_0008),
        "the second block lies straight after the first"
    );
    assert_eq!(model.access(STREAM, iova + 0x3000, true), None);
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
    for offset in [0, 0x1000, 0x2000] {
        assert_eq!(model.access(STREAM, iova + offset, false), None);
    }
}

#[test]
fn revocation_blocks_the_stream_and_leaves_every_carve_unreachable() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(translation.revoke(DEVICE, 1));
    assert_eq!(model.access(STREAM, iova, true), None);
    assert_eq!(model.attached(STREAM), None);
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
    assert_eq!(model.domains(), 0);
}

#[test]
fn a_successor_gets_a_fresh_domain_and_its_predecessor_stays_unreachable() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let first = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation.revoke(DEVICE, 1);
    let second = translation
        .map(DEVICE, 2, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(STREAM, second, false), Some(0x9000_0000));
    assert_eq!(translation.unmap(DEVICE, 1, 0, first), Ok(()));
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::DeviceGone),
        "a revoked generation carves nothing more"
    );
}

#[test]
fn an_owner_never_revoked_is_retired_before_its_successor_carves() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let first = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation
        .map(DEVICE, 2, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.domains(), 1);
    assert_eq!(
        model
            .access(STREAM, first, false)
            .filter(|&p| p == 0x8000_0000),
        None
    );
}

#[test]
fn an_unmap_is_confirmed_and_a_second_is_harmless() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(model.access(STREAM, iova, false).is_some());
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
    assert_eq!(model.access(STREAM, iova, false), None);
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
}

#[test]
fn an_unconfirmed_revocation_keeps_its_generation_unconfirmed_for_good() {
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(!translation.revoke(DEVICE, 1));
    assert_eq!(
        translation.unmap(DEVICE, 1, 0, iova),
        Err(DmaError::Unconfirmed)
    );
}

/// Frames past what a unit names are told apart from a unit that refuses, so a
/// driver does without what its device could never reach.
#[test]
fn frames_past_what_the_unit_names_are_out_of_reach() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let map = |phys| translation.map(DEVICE, 1, 0, &[block(phys)], 0, DmaAccess::ReadWrite);
    assert_eq!(map(1 << 46), Err(DmaError::OutOfReach));
    map(0x8000_0000).expect("frames it does name");
}

#[test]
fn a_revoked_generation_carves_nothing_more() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation.revoke(DEVICE, 1);
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::DeviceGone)
    );
    assert_eq!(model.attached(STREAM), None, "no domain was made for it");
}

#[test]
fn an_unconfirmed_end_takes_no_successor() {
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation.revoke(DEVICE, 1);
    assert_eq!(
        translation.map(DEVICE, 2, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::Translation),
        "refused before it maps, so its block is free to go back"
    );
    assert_eq!(
        translation.unmap(DEVICE, 1, 0, iova),
        Err(DmaError::Unconfirmed),
        "the refused successor did not displace the record"
    );
}

#[test]
fn the_kernel_s_own_device_takes_no_driver() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(
            DEVICE,
            KERNEL_OWNER,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::KernelOwned)
    );
    assert!(translation.revoke(DEVICE, 1));
    assert_eq!(
        model.access(STREAM, iova, true),
        Some(0x8000_0000),
        "a driver's end leaves the kernel's domain alone"
    );
}

#[test]
fn a_removed_node_is_forgotten_and_its_carves_are_unreachable() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    tree.drop_node(DEVICE);
    assert!(translation.forget(DEVICE));
    assert_eq!(model.access(STREAM, iova, true), None);
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::DeviceGone)
    );
    assert_eq!(translation.reserve(DEVICE), Err(DmaError::DeviceGone));
}

#[test]
fn a_removed_node_whose_end_is_unconfirmed_stays_recorded() {
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let translation = started(model, tree, Vec::new());
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    tree.drop_node(DEVICE);
    assert!(!translation.forget(DEVICE), "the unit could not confirm it");
    assert_eq!(
        translation.unmap(DEVICE, 1, 0, iova),
        Err(DmaError::Unconfirmed)
    );
}

#[test]
fn custody_is_taken_only_for_a_node_the_tree_holds() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert_eq!(translation.reserve(DEVICE), Ok(()));
    assert_eq!(translation.reserve(9), Err(DmaError::DeviceGone));
}

#[test]
fn a_failed_adoption_gives_every_stream_its_firmware_windows_back() {
    let (model, tree) = rig!(Behaviour::Correct);
    let shared = STREAM + 1;
    let window = firmware_window(STREAM);
    let mut pair = HwNode::new(8, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
    pair.push_resource(HwResource::iommu_stream(
        IommuStreams::new(UNIT_NODE, STREAM, 2).unwrap(),
    ))
    .unwrap();
    pair.push_resource(HwResource::iommu_group_member(IommuGroup::new(
        UNIT_NODE, STREAM,
    )))
    .unwrap();
    tree.add(&pair);
    let translation = started(model, tree, vec![window]);
    // A tree whose groups disagree on who shares a stream: the unit itself
    // still refuses the second owner the stream.
    tree.add(&grouped(9, shared, shared));
    translation
        .map(9, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();

    assert_eq!(
        translation.map(8, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::Translation),
        "a stream another owner holds"
    );
    assert_eq!(
        model.access(STREAM, 0x7B80_0040, false),
        Some(0x7B80_0040),
        "the stream the adoption took from firmware has its windows again"
    );
}

/// A node the unit has no endpoint for is not behind it, so it carves nothing
/// translated; one with an alias the unit has no endpoint for is translated
/// through the stream it has.
#[test]
fn a_node_the_unit_has_no_endpoint_for_carves_nothing() {
    const ALIASED: u32 = 0x40;
    let (model, tree) = rig!(Behaviour::NoEndpointFrom(ALIASED));
    let translation = started(model, tree, Vec::new());
    tree.add(&grouped(8, ALIASED + 1, ALIASED + 1));
    assert_eq!(
        translation.map(8, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::Translation)
    );
    let mut aliased = HwNode::new(9, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
    aliased
        .push_resource(HwResource::iommu_stream(
            IommuStreams::new(UNIT_NODE, ALIASED - 1, 2).unwrap(),
        ))
        .unwrap();
    aliased
        .push_resource(HwResource::iommu_group_member(IommuGroup::new(
            UNIT_NODE,
            ALIASED - 1,
        )))
        .unwrap();
    tree.add(&aliased);
    let iova = translation
        .map(9, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(ALIASED - 1, iova, true), Some(0x9000_0000));
}

#[test]
fn firmware_windows_stay_reachable_before_during_and_after_an_owner() {
    let (model, tree) = rig!(Behaviour::Correct);
    let window = firmware_window(STREAM);
    let translation = started(model, tree, vec![window]);
    let inside = 0x7B80_0040;
    assert_eq!(
        model.access(STREAM, inside, true),
        Some(inside),
        "before an owner"
    );
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(
        model.access(STREAM, inside, true),
        Some(inside),
        "under the owner"
    );
    assert!(
        !(0x7B80_0000..0x7B90_0000).contains(&iova),
        "the window is no IOVA"
    );
    translation.revoke(DEVICE, 1);
    assert_eq!(
        model.access(STREAM, inside, true),
        Some(inside),
        "after the owner"
    );
    assert_eq!(model.access(STREAM, iova, true), None);
}

/// A window firmware keeps for reading alone is kept for reading alone,
/// before an owner and under one.
#[test]
fn a_firmware_window_keeps_only_the_access_firmware_allows() {
    let (model, tree) = rig!(Behaviour::Correct);
    let window =
        IommuReservedWindow::new(STREAM, 0x7B80_0000, 0x10_0000, ReservedAccess::Read).unwrap();
    let translation = started(model, tree, vec![window]);
    let inside = 0x7B80_0040;
    assert_eq!(model.access(STREAM, inside, false), Some(inside));
    assert_eq!(model.access(STREAM, inside, true), None, "before an owner");
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(STREAM, inside, false), Some(inside));
    assert_eq!(model.access(STREAM, inside, true), None, "under the owner");
}

/// A node whose messages are written to `DOORBELL`, mastering DMA as
/// `DOORBELLED_STREAM` in a group of its own.
const DOORBELLED: u32 = 8;
const DOORBELLED_STREAM: u32 = 0x0011;
const DOORBELL: Range<u64> = 0x0809_0000..0x0809_1000;

fn doorbelled_node() -> HwNode {
    let mut node = device_node(DOORBELLED, DOORBELLED_STREAM);
    node.push_resource(HwResource::msi_doorbell(DOORBELL.start, PAGE).unwrap())
        .unwrap();
    node
}

/// A node's doorbell is mapped at its own address in its domain, for writes
/// alone where the unit can leave the read out, and is no IOVA a carve gets.
#[test]
fn a_node_s_doorbell_takes_its_writes_in_its_domain_and_nothing_else() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&doorbelled_node());
    let inside = DOORBELL.start + 0x40;
    assert_eq!(
        model.access(DOORBELLED_STREAM, inside, true),
        None,
        "a node with no owner reaches no doorbell"
    );
    let iova = translation
        .map(
            DOORBELLED,
            1,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(model.access(DOORBELLED_STREAM, inside, true), Some(inside));
    assert_eq!(
        model.access(DOORBELLED_STREAM, inside, false),
        None,
        "a doorbell is written, never read"
    );
    assert!(!DOORBELL.contains(&iova), "the doorbell is no IOVA");
    assert_eq!(
        model.access(STREAM, inside, true),
        None,
        "another node's domain maps no doorbell it was not given"
    );
    translation.revoke(DOORBELLED, 1);
    assert_eq!(model.access(DOORBELLED_STREAM, inside, true), None);
}

/// Where the unit's tables cannot grant a write alone, the doorbell is
/// mapped readable too rather than the node refused its domain.
#[test]
fn a_doorbell_is_readable_too_where_the_unit_grants_no_write_alone() {
    let (model, tree) = rig!(Behaviour::NoWriteOnly);
    let translation = started(model, tree, Vec::new());
    tree.add(&doorbelled_node());
    translation
        .map(
            DOORBELLED,
            1,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let inside = DOORBELL.start + 0x40;
    assert_eq!(model.access(DOORBELLED_STREAM, inside, true), Some(inside));
    assert_eq!(model.access(DOORBELLED_STREAM, inside, false), Some(inside));
}

/// Where the unit takes a write to the doorbell as a message, the domain
/// keeps the doorbell's page clear of carves and maps nothing there, and the
/// node's streams are confined to the file the port names.
#[test]
fn a_unit_intercepting_messages_keeps_the_doorbell_clear_and_confines_the_node() {
    const STREAMLESS: u32 = 9;
    let (model, tree) = rig!(Behaviour::ConfinesMessages);
    let translation = started(model, tree, Vec::new());
    tree.add(&doorbelled_node());
    tree.add(&HwNode::new(
        STREAMLESS,
        HW_NODE_ROOT_ID,
        HwDeviceClass::Network,
    ));
    let notice = Notice {
        address: DOORBELL.start,
        data: 3,
    };
    translation
        .confine_messages(DOORBELLED, DOORBELL.start, 0x9000_0200, notice)
        .unwrap();
    assert_eq!(
        model.confined(DOORBELLED_STREAM),
        Some((DOORBELL.start, 0x9000_0200, notice))
    );
    assert_eq!(
        translation.confine_messages(STREAMLESS, DOORBELL.start, 0x9000_0400, notice),
        Err(RemapError::Unsupported),
        "a node naming no stream"
    );
    let iova = translation
        .map(
            DOORBELLED,
            1,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert!(!DOORBELL.contains(&iova), "the doorbell is no IOVA");
    let inside = DOORBELL.start + 0x40;
    assert_eq!(
        model.access(DOORBELLED_STREAM, inside, false),
        None,
        "nothing is mapped there"
    );
}

/// A bridged function's messages arrive as its alias, which is confined with
/// its own streams; a stream named twice is confined once.
#[test]
fn a_node_s_aliases_are_confined_with_its_own_streams() {
    let (model, tree) = rig!(Behaviour::ConfinesMessages);
    let translation = started(model, tree, Vec::new());
    let node = aliased(aliased(doorbelled_node(), ALIAS), DOORBELLED_STREAM);
    tree.add(&node);
    let notice = Notice {
        address: DOORBELL.start,
        data: 3,
    };
    translation
        .confine_messages(DOORBELLED, DOORBELL.start, 0x9000_0200, notice)
        .unwrap();
    for stream in [DOORBELLED_STREAM, ALIAS] {
        assert_eq!(
            model.confined(stream),
            Some((DOORBELL.start, 0x9000_0200, notice)),
            "{stream}"
        );
    }
}

/// A unit that cannot confine messages is refused, the node unconfined.
#[test]
fn a_unit_that_cannot_confine_messages_refuses_the_node() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&doorbelled_node());
    let notice = Notice {
        address: DOORBELL.start,
        data: 3,
    };
    assert_eq!(
        translation.confine_messages(DOORBELLED, DOORBELL.start, 0x9000_0200, notice),
        Err(RemapError::Unsupported)
    );
    assert_eq!(model.confined(DOORBELLED_STREAM), None);
}

/// A reference unit seen through: at each attach it notes whether the owner
/// it watches held its state, and where told to refuses the attaching thread
/// every allocation from then on; it confirms no sync of the domain named.
struct Watching {
    model: &'static ModelUnit<'static>,
    owner: SpinLock<Option<Arc<Owner>>>,
    attaches: SpinLock<Vec<(u32, bool)>>,
    /// The next attach starves its thread of the heap.
    starve: AtomicBool,
    /// The domain whose syncs go unconfirmed.
    unconfirmed: SpinLock<Option<DomainId>>,
    /// Faults refused that it kept no record of, handed over once.
    lost: core::sync::atomic::AtomicU64,
}

impl Watching {
    fn over(model: &'static ModelUnit<'static>) -> &'static Self {
        crate::forever(Box::new(Self {
            model,
            owner: SpinLock::new(None),
            attaches: SpinLock::new(Vec::new()),
            starve: AtomicBool::new(false),
            unconfirmed: SpinLock::new(None),
            lost: core::sync::atomic::AtomicU64::new(0),
        }))
    }
}

impl IommuUnit for Watching {
    fn profile(&self) -> UnitProfile {
        self.model.profile()
    }

    fn enable(&self) -> Result<(), IommuError> {
        self.model.enable()
    }

    fn create_domain(&self, _aperture: u64) -> Result<DomainId, IommuError> {
        self.model.create_domain(u64::MAX)
    }

    fn destroy_domain(&self, domain: DomainId) -> Result<(), IommuError> {
        self.model.destroy_domain(domain)
    }

    fn attach(&self, stream: u32, domain: DomainId) -> Result<(), IommuError> {
        if let Some(owner) = &*self.owner.lock() {
            self.attaches.lock().push((stream, owner.state.is_locked()));
        }
        let attached = self.model.attach(stream, domain);
        if self.starve.swap(false, Ordering::Relaxed) {
            crate::test_alloc::refuse_allocations_on_current_thread(true);
        }
        attached
    }

    fn block(&self, stream: u32) -> Result<(), IommuError> {
        self.model.block(stream)
    }

    fn silence(&self, stream: u32) -> Result<(), IommuError> {
        self.model.silence(stream)
    }

    fn map(
        &self,
        domain: DomainId,
        iova: u64,
        phys: u64,
        len: u64,
        access: Access,
    ) -> Result<(), IommuError> {
        self.model.map(domain, iova, phys, len, access)
    }

    fn unmap(&self, domain: DomainId, iova: u64, len: u64) -> Result<(), IommuError> {
        self.model.unmap(domain, iova, len)
    }

    fn sync(&self, domain: DomainId) -> Result<(), IommuError> {
        if *self.unconfirmed.lock() == Some(domain) {
            return Err(IommuError::Unconfirmed);
        }
        self.model.sync(domain)
    }

    fn route_faults(&self, route: tairix_kernel_iommu_api::FaultRoute) -> Result<(), IommuError> {
        self.model.route_faults(route)
    }

    fn unroute_faults(&self) -> Result<(), IommuError> {
        self.model.unroute_faults()
    }

    fn drain_faults(&self, sink: &mut dyn FnMut(Fault)) -> bool {
        self.model.drain_faults(sink)
    }

    fn take_lost_faults(&self) -> u64 {
        self.lost.swap(0, Ordering::Relaxed)
    }

    fn integrated(&self) -> Option<&dyn IntegratedUnit> {
        self.model.integrated()
    }
}

/// Faults a unit refused with no room to record them are counted dropped, and
/// reported with the next fault the unit's budget records.
#[test]
fn faults_a_unit_lost_are_counted_dropped_and_reported_with_the_next_record() {
    let (model, tree) = rig!(Behaviour::Correct);
    let watching = Watching::over(model);
    tree.add(&device_node(DEVICE, STREAM));
    let (translation, _) = Translation::started(
        vec![Unit {
            node: UNIT_NODE,
            unit: watching,
            reserved: Vec::new(),
            faults: FaultSignal::Message,
            family: DmaUnitFamily::Vtd,
            counts: FaultCounts::default(),
            requested: RequestedFaults::default(),
        }],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    );
    watching.lost.store(5, Ordering::Relaxed);
    let mut budget = FaultBudget::new(SMALL, 0).unwrap();
    translation.drain_pass(0, &mut budget, audit_sink(), &NoClock);
    assert_eq!(units(&translation)[0].faults_dropped, 5);
    assert_eq!(budget.charge(STREAM, 0).suppressed, 5, "told with the next");
    translation.drain_pass(0, &mut budget, audit_sink(), &NoClock);
    assert_eq!(units(&translation)[0].faults_dropped, 5, "taken once");
}

#[test]
fn an_end_is_published_only_once_its_streams_are_back_with_firmware() {
    let (model, tree) = rig!(Behaviour::Correct);
    let watching = Watching::over(model);
    tree.add(&device_node(DEVICE, STREAM));
    let (translation, outcomes) = Translation::started(
        vec![Unit {
            node: UNIT_NODE,
            unit: watching,
            reserved: vec![firmware_window(STREAM)],
            faults: FaultSignal::Message,
            family: DmaUnitFamily::Vtd,
            counts: FaultCounts::default(),
            requested: RequestedFaults::default(),
        }],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Translating(
                Quiesced::default(),
                tairix_kernel_iommu_api::Tables::Walked(tairix_kernel_iommu_api::Stage::Second),
            )
        )]
    );
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    *watching.owner.lock() = translation.owners.lock().nodes.get(&DEVICE).cloned();

    assert!(translation.revoke(DEVICE, 1));
    assert_eq!(
        *watching.attaches.lock(),
        [(STREAM, true)],
        "a successor waiting on the end cannot adopt the stream mid-restore"
    );
    assert_eq!(
        model.access(STREAM, 0x7B80_0040, false),
        Some(0x7B80_0040),
        "back in its firmware domain"
    );
}

#[test]
fn a_unit_that_will_not_enable_is_dropped_and_translates_nothing() {
    let (model, tree) = rig!(Behaviour::RefusesEnable);
    tree.add(&device_node(DEVICE, STREAM));
    let audit = audit_sink();
    let (translation, outcomes) = Translation::started(
        vec![unit(model, Vec::new())],
        vec![REGISTERS],
        tree,
        audit,
        None,
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Stranded(Refusal::Unit(IommuError::Hardware), Quiesced::default())
        )]
    );
    assert_eq!(translation.units(), 0);
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Stranded {
            unit: Some(UNIT_NODE)
        },
        "behind a unit that translates nothing, no DMA at all"
    );
    assert!(translation.strands());
}

#[test]
fn a_unit_s_registers_are_guarded() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert!(translation.guards(0xFED9_0000, PAGE));
    assert!(
        translation.guards(0xFED8_F000, 2 * PAGE),
        "a window reaching in"
    );
    assert!(translation.guards(0xFED9_0FFC, 4));
    assert!(!translation.guards(0xFED9_1000, PAGE));
    assert!(!translation.guards(0xFED8_F000, PAGE));
}

/// A unit node keyed `compatible`, granted `windows`.
fn granted_unit(compatible: &[u8], windows: &[HwResource]) -> HwNode {
    let mut unit = HwNode::new(UNIT_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Iommu);
    unit.push_match_key(HwMatchKey::compatible(compatible).unwrap())
        .unwrap();
    for &window in windows {
        unit.push_resource(window).unwrap();
    }
    unit
}

/// A unit node keyed `compatible`, granted a window its bus bounds nothing
/// in, through which its DMA snoops.
fn snooping_unit(compatible: &[u8]) -> HwNode {
    granted_unit(compatible, &[HwResource::dma(0, 0, DmaCoherence::Snooped)])
}

/// A snooping unit's node stating the width of the physical addresses its
/// platform lets it name.
fn stated_unit(compatible: &[u8], bits: u64) -> HwNode {
    let mut unit = snooping_unit(compatible);
    unit.push_resource(HwResource::property(HwProperty::PhysicalAddressBits, bits))
        .unwrap();
    unit
}

/// Every family keeps a unit's tables, queues and records through the CPU's
/// caches, so a unit whose window does not snoop them is never taken over:
/// the devices behind it master nothing.
#[test]
fn a_unit_that_does_not_say_it_snoops_is_refused() {
    use tairix_abi::sysinfo::DmaUnitState;
    let env = UnitEnv {
        mmio: &|_, _| panic!("no register is reached"),
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    let unsnooped = granted_unit(
        tairix_kernel_iommu_smmuv3::COMPATIBLE,
        &[HwResource::dma(0, 0, DmaCoherence::Unsnooped)],
    );
    assert_eq!(take_over(&unsnooped, &env).err(), Some(Refusal::Unsnooped));
    let (_, tree) = rig!(Behaviour::Correct);
    let translation = Translation::start(
        Vec::new(),
        vec![Stranded::of(&unsnooped, Refusal::Unsnooped)],
        Vec::new(),
        tree,
        audit_sink(),
        None,
        &mut |_, _| {},
    );
    assert_eq!(units(&translation)[0].state, DmaUnitState::Unsnooped);
}

/// What a unit walks and writes is named by physical address, so a unit, or
/// the master it is inside, granted no one window it masters memory through
/// untranslated — none, several, or a viewport moving its addresses — is
/// never taken over: the devices behind it master nothing.
#[test]
fn a_unit_granted_no_one_untranslated_window_is_refused() {
    use tairix_abi::sysinfo::{DmaUnitFamily, DmaUnitState};
    let env = UnitEnv {
        mmio: &|_, _| panic!("no register is reached"),
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: Some(&EVERY_LINE),
        clock: &NoClock,
        function: None,
        reset: Some(&ONE_RESET),
        node: &pm_block,
    };
    let snooped = HwResource::dma(0, 0, DmaCoherence::Snooped);
    let moved = HwResource::dma_translated(
        0x1_0000_0000,
        0x1_0000_0000,
        0x4_0000_0000,
        DmaCoherence::Snooped,
    );
    let smmu =
        |windows: &[HwResource]| granted_unit(tairix_kernel_iommu_smmuv3::COMPATIBLE, windows);
    let silent = smmu(&[]);
    for unit in [
        silent,
        smmu(&[snooped, snooped]),
        smmu(&[moved]),
        gpu_bare(CORE),
    ] {
        assert_eq!(take_over(&unit, &env).err(), Some(Refusal::NoDmaWindow));
    }
    let (_, tree) = rig!(Behaviour::Correct);
    let translation = Translation::start(
        Vec::new(),
        vec![Stranded::of(&silent, Refusal::NoDmaWindow)],
        Vec::new(),
        tree,
        audit_sink(),
        None,
        &mut |_, _| {},
    );
    let listed = units(&translation);
    assert_eq!(listed[0].family, DmaUnitFamily::Smmuv3);
    assert_eq!(listed[0].state, DmaUnitState::NoDmaWindow);
}

/// A unit reaches its tables through the one window its node grants it
/// untranslated; a translated window beside it, such as a peripheral aperture
/// its bus also maps, changes nothing.
#[test]
fn a_unit_reaches_its_tables_through_its_one_untranslated_window() {
    let aperture =
        HwResource::dma_translated(0xFF80_0000, 0x0380_0000, 0x7C00_0000, DmaCoherence::Snooped);
    let smmu =
        |windows: &[HwResource]| granted_unit(tairix_kernel_iommu_smmuv3::COMPATIBLE, windows);
    assert_eq!(
        bus_grant(&smmu(&[
            aperture,
            HwResource::dma(0, 0, DmaCoherence::Snooped)
        ])),
        Ok((UNBOUNDED_BUS, DmaCoherence::Snooped))
    );
    let bounded = HwResource::dma(0x1_0000_0000, 0x1_0000_0000, DmaCoherence::Unsnooped);
    assert_eq!(
        bus_grant(&smmu(&[bounded, aperture])),
        Ok((0x1_0000_0000, DmaCoherence::Unsnooped))
    );
    assert_eq!(bus_grant(&smmu(&[aperture])), Err(Refusal::NoDmaWindow));
}

#[test]
fn a_unit_no_family_drives_or_whose_registers_are_unreachable_is_refused() {
    let env = UnitEnv {
        mmio: &|_, _| None,
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    let mut other = HwNode::new(UNIT_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Iommu);
    other
        .push_match_key(HwMatchKey::compatible(b"example,iommu").unwrap())
        .unwrap();
    assert_eq!(take_over(&other, &env).err(), Some(Refusal::Unmatched));

    let mut vtd = stated_unit(tairix_kernel_iommu_vtd::COMPATIBLE, 48);
    assert_eq!(take_over(&vtd, &env).err(), Some(Refusal::NoRegisters));
    vtd.push_resource(HwResource::mmio(0xFED9_0000, PAGE))
        .unwrap();
    assert_eq!(
        take_over(&vtd, &env).err(),
        Some(Refusal::NoRegisters),
        "a port that cannot map the registers"
    );
}

/// VT-d and AMD-Vi take the width of the physical addresses a unit names from
/// its platform, so a node stating none is refused before its registers are
/// reached.
#[test]
fn a_unit_whose_platform_states_no_width_is_refused() {
    use tairix_abi::sysinfo::DmaUnitState;
    let env = UnitEnv {
        mmio: &|_, _| panic!("no register is reached"),
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    for compatible in [
        tairix_kernel_iommu_vtd::COMPATIBLE,
        tairix_kernel_iommu_amdvi::COMPATIBLE,
    ] {
        let mut unit = snooping_unit(compatible);
        unit.push_resource(HwResource::mmio(0xFED9_0000, PAGE))
            .unwrap();
        assert_eq!(take_over(&unit, &env).err(), Some(Refusal::NoWidth));
        let (_, tree) = rig!(Behaviour::Correct);
        let translation = Translation::start(
            Vec::new(),
            vec![Stranded::of(&unit, Refusal::NoWidth)],
            Vec::new(),
            tree,
            audit_sink(),
            None,
            &mut |_, _| {},
        );
        assert_eq!(units(&translation)[0].state, DmaUnitState::NoWidth);
    }
}

/// The register window is built over the port's mapping and the family reads
/// the unit through it: registers reporting no queued invalidation are a unit
/// this family cannot drive.
#[test]
fn a_mapped_unit_its_family_cannot_drive_is_refused() {
    #[repr(C, align(4096))]
    struct Registers([u64; 512]);
    // Outlives every access: the refused unit is dropped inside `take_over`.
    let mut registers = Registers([0; 512]);
    let window = NonNull::from(&mut registers.0).cast::<u8>();
    let env = UnitEnv {
        mmio: &move |base, len| {
            (base == 0xFED9_0000 && usize::try_from(PAGE) == Ok(len)).then_some(window)
        },
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    let mut vtd = stated_unit(tairix_kernel_iommu_vtd::COMPATIBLE, 48);
    vtd.push_resource(HwResource::mmio(0xFED9_0000, PAGE))
        .unwrap();
    assert_eq!(
        take_over(&vtd, &env).err(),
        Some(Refusal::Unit(IommuError::OutOfRange))
    );
}

/// A virtio-mmio slot named a translation unit but holding none is a take-over
/// its family failed, and its record is one a client decodes.
#[test]
fn a_virtio_mmio_slot_holding_no_virtio_iommu_lists_as_failed() {
    use tairix_abi::sysinfo::{DmaUnitFamily, DmaUnitState};
    #[repr(C, align(4096))]
    struct Registers([u64; 512]);
    // A slot whose magic reads zero: no virtio device at all.
    let mut registers = Registers([0; 512]);
    let window = NonNull::from(&mut registers.0).cast::<u8>();
    let env = UnitEnv {
        mmio: &move |base, len| {
            (base == 0xFED9_0000 && usize::try_from(PAGE) == Ok(len)).then_some(window)
        },
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    let mut slot = snooping_unit(tairix_virtio::transport_mmio::COMPATIBLE.as_bytes());
    slot.push_resource(HwResource::mmio(0xFED9_0000, PAGE))
        .unwrap();
    let refusal = take_over(&slot, &env)
        .err()
        .expect("no virtio-iommu answers");
    assert_eq!(refusal, Refusal::Unit(IommuError::Hardware));

    let (_, tree) = rig!(Behaviour::Correct);
    let translation = Translation::start(
        Vec::new(),
        vec![Stranded::of(&slot, refusal)],
        Vec::new(),
        tree,
        audit_sink(),
        None,
        &mut |_, _| {},
    );
    let listed = units(&translation);
    assert_eq!(listed[0].family, DmaUnitFamily::VirtioMmio);
    assert_eq!(listed[0].state, DmaUnitState::Failed);
    assert_eq!(
        Stranded::of(&slot, Refusal::Unmatched).family,
        DmaUnitFamily::Unmatched,
        "a unit no family drives names none"
    );
}

/// An AMD-Vi node is taken over by its own family, which reads the unit
/// through the mapped window: one without host translation is refused, one
/// whose tables cannot be had is exhausted, and one whose can is kept.
#[test]
fn an_amd_vi_unit_is_taken_over_by_its_own_family() {
    const LEN: u64 = 0x4000;
    #[repr(C, align(4096))]
    struct Registers([u64; 0x800]);
    // Leaked: a unit taken over keeps reaching its registers.
    let registers = crate::forever(Box::new(Registers([0; 0x800])));
    let window = NonNull::from(&mut registers.0).cast::<u8>();
    let mut amdvi = stated_unit(tairix_kernel_iommu_amdvi::COMPATIBLE, 40);
    amdvi
        .push_resource(HwResource::mmio(0xFED8_0000, LEN))
        .unwrap();
    let starved: &'static tairix_kernel_iommu_api::hostmem::HostFrames = crate::forever(Box::new(
        tairix_kernel_iommu_api::hostmem::HostFrames::new(0x3_0000_0000),
    ));
    starved.limit(0);
    for (features, frames, refusal) in [
        (0b11 << 10, &NO_FRAMES, Some(IommuError::OutOfRange)),
        (0, starved, Some(IommuError::Exhausted)),
        (0, &NO_FRAMES, None),
    ] {
        // SAFETY: the window is this test's own, and no access through it is
        // live while the features word is written.
        unsafe { window.cast::<u64>().add(6).write_volatile(features) };
        let env = UnitEnv {
            mmio: &move |base, len| {
                (base == 0xFED8_0000 && usize::try_from(LEN) == Ok(len)).then_some(window)
            },
            mapped: &MappedRegisters::default(),
            frames,
            coherence: None,
            clock: &NoClock,
            function: None,
            reset: None,
            node: &|_| None,
        };
        match take_over(&amdvi, &env) {
            Ok(unit) => {
                assert_eq!(refusal, None);
                assert_eq!(unit.node, UNIT_NODE);
                assert_eq!(unit.unit.profile().reach.input_bits, 48);
                assert_eq!(unit.unit.profile().reach.output_bits, 40);
            }
            Err(refused) => assert_eq!(Some(refused), refusal.map(Refusal::Unit)),
        }
    }
}

/// A unit's bus bounds what it walks and writes where its window says so:
/// its tables come from below the window's top, and none can be had where no
/// free memory lies below it.
#[test]
fn a_unit_granted_a_bounded_window_reaches_no_further_than_it() {
    const LEN: u64 = 0x4000;
    #[repr(C, align(4096))]
    struct Registers([u64; 0x800]);
    for (top, reached) in [
        (4 * NO_FRAMES_AT, Ok(4 * NO_FRAMES_AT)),
        (NO_FRAMES_AT, Err(IommuError::Exhausted)),
    ] {
        // A unit kept goes on reaching its own registers.
        let registers = crate::forever(Box::new(Registers([0; 0x800])));
        let window = NonNull::from(&mut registers.0).cast::<u8>();
        let env = UnitEnv {
            mmio: &move |base, len| {
                (base == 0xFED8_0000 && usize::try_from(LEN) == Ok(len)).then_some(window)
            },
            mapped: &MappedRegisters::default(),
            frames: &NO_FRAMES,
            coherence: None,
            clock: &NoClock,
            function: None,
            reset: None,
            node: &|_| None,
        };
        let amdvi = granted_unit(
            tairix_kernel_iommu_amdvi::COMPATIBLE,
            &[
                HwResource::dma(top, top, DmaCoherence::Snooped),
                HwResource::property(HwProperty::PhysicalAddressBits, 40),
                HwResource::mmio(0xFED8_0000, LEN),
            ],
        );
        let reach = take_over(&amdvi, &env).map(|unit| unit.unit.profile().reach);
        assert_eq!(
            reach.map(|reach| (reach.bus_limit, reach.output_limit())),
            reached.map(|top| (top, top)).map_err(Refusal::Unit)
        );
    }
}

/// No register is reached through two windows, whatever the tree states: a
/// unit naming registers a window already reaches is refused, one beside
/// them is not.
#[test]
fn registers_a_window_already_reaches_are_refused_a_second() {
    const BASE: u64 = 0xFED8_0000;
    const LEN: u64 = 0x4000;
    #[repr(C, align(4096))]
    struct Registers([u64; 0x800]);
    let page = || {
        let registers = crate::forever(Box::new(Registers([0; 0x800])));
        NonNull::from(&mut registers.0).cast::<u8>()
    };
    let (first, beside) = (page(), page());
    let env = UnitEnv {
        mmio: &move |base, len| {
            let page = if base == BASE + LEN { beside } else { first };
            (usize::try_from(LEN) == Ok(len)).then_some(page)
        },
        mapped: &MappedRegisters::default(),
        frames: &NO_FRAMES,
        coherence: None,
        clock: &NoClock,
        function: None,
        reset: None,
        node: &|_| None,
    };
    let amdvi = |base| {
        let mut unit = stated_unit(tairix_kernel_iommu_amdvi::COMPATIBLE, 40);
        unit.push_resource(HwResource::mmio(base, LEN)).unwrap();
        unit
    };
    assert!(take_over(&amdvi(BASE), &env).is_ok());
    for (base, why) in [
        (BASE, "the same registers"),
        (BASE + LEN - 0x1000, "registers overlapping them"),
    ] {
        assert_eq!(
            take_over(&amdvi(base), &env).err(),
            Some(Refusal::NoRegisters),
            "{why}"
        );
    }
    assert!(
        take_over(&amdvi(BASE + LEN), &env).is_ok(),
        "registers beside them"
    );
}

struct NoClock;

impl Clock for NoClock {
    fn now_ns(&self) -> u64 {
        0
    }
}

const NO_FRAMES_AT: u64 = 0x2_0000_0000;
static NO_FRAMES: tairix_kernel_iommu_api::hostmem::HostFrames =
    tairix_kernel_iommu_api::hostmem::HostFrames::new(NO_FRAMES_AT);

fn audit_sink() -> &'static TestSink {
    crate::forever(Box::new(TestSink::new()))
}

fn recorded(sink: &TestSink, event: AuditEvent) -> Vec<CapturedEvent> {
    sink.snapshot()
        .into_iter()
        .filter(|captured| captured.id == event.id())
        .collect()
}

fn field<'a>(event: &'a CapturedEvent, key: &str) -> Option<&'a str> {
    event
        .fields
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

const SMALL: FaultLimits = FaultLimits {
    window_ns: tairix_abi::time::NANOS_PER_SEC_U64,
    stream_records: 1,
    unit_records: 8,
    storm: 3,
    drains: 8,
    streams: 4,
};

#[test]
fn a_fault_on_an_owned_stream_is_recorded_against_its_device() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    let sink = audit_sink();
    let mut budget = FaultBudget::new(FAULT_LIMITS, 0).unwrap();
    assert!(!translation.drain_pass(0, &mut budget, sink, &NoClock));
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(faults.len(), 1);
    for (key, value) in [
        ("unit", "100"),
        ("node", "7"),
        ("stream", "16"),
        ("iova", "4096"),
        ("access", "write"),
        ("reason", "unmapped"),
        ("suppressed", "0"),
    ] {
        assert_eq!(field(&faults[0], key), Some(value), "{key}");
    }
}

#[test]
fn a_full_queue_of_one_stream_s_records_drained_at_once_storms_nothing() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    for _ in 0..tairix_kernel_iommu_api::FAULT_QUEUE_RECORDS {
        assert_eq!(model.access(STREAM, PAGE, true), None);
    }
    let sink = audit_sink();
    let mut budget = FaultBudget::new(FAULT_LIMITS, 0).unwrap();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    assert!(
        recorded(sink, AuditEvent::DmaTranslationStorm).is_empty(),
        "a backlog one drain finds is no storm"
    );
    assert!(!model.silenced(STREAM));
}

fn units(translation: &Translation) -> Vec<tairix_abi::sysinfo::DmaUnitRecord> {
    let bytes = translation.unit_records(0, 16).unwrap();
    bytes
        .chunks(tairix_abi::sysinfo::DmaUnitRecord::WIRE_LEN)
        .map(|chunk| tairix_abi::sysinfo::DmaUnitRecord::from_bytes(chunk).unwrap())
        .collect()
}

#[test]
fn an_administrator_reads_each_unit_its_owners_and_what_its_faults_came_to() {
    use tairix_abi::sysinfo::{DmaFaultSignal, DmaTables, DmaUnitState};
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let [unit] = units(&translation)[..] else {
        panic!("one unit");
    };
    assert_eq!(unit.node, UNIT_NODE);
    assert_eq!(unit.state, DmaUnitState::Translating);
    assert_eq!(
        unit.faults,
        DmaFaultSignal::Unheard,
        "nothing drains them yet"
    );
    assert_eq!(unit.tables, DmaTables::SecondStage);
    assert_eq!(unit.owners, 0);

    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let issued = 3;
    for _ in 0..issued {
        assert_eq!(model.access(STREAM, PAGE, true), None);
    }
    let sink = audit_sink();
    let mut budget = FaultBudget::new(SMALL, 0).unwrap();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    let storms = recorded(sink, AuditEvent::DmaTranslationStorm).len() as u64;
    let audited = recorded(sink, AuditEvent::DmaTranslationFault).len() as u64 + storms;
    let unit = units(&translation)[0];
    assert_eq!(unit.owners, 1);
    assert_eq!(unit.faults_recorded, audited);
    assert_eq!(unit.faults_dropped, issued - audited);
    assert!(unit.faults_dropped > 0, "the stream's share ran out");
    assert_eq!(
        unit.streams_silenced, storms,
        "the storm silenced its stream"
    );
    assert!(model.silenced(STREAM));
    assert!(
        translation.unit_records(1, 16).unwrap().is_empty(),
        "paged past the end"
    );
}

/// A unit is listed by how its faults reach the kernel only while a task
/// drains them: one whose message could not be had is heard by nothing.
#[test]
fn a_unit_is_listed_by_how_its_faults_are_heard() {
    use tairix_abi::sysinfo::DmaFaultSignal;
    for (msi, heard) in [
        (
            Some(vector() as &'static dyn KernelMsiFacility),
            DmaFaultSignal::Message,
        ),
        (None, DmaFaultSignal::Unheard),
    ] {
        let (model, tree) = rig!(Behaviour::Correct);
        let translation: &'static Translation =
            crate::forever(Box::new(started(model, tree, Vec::new())));
        let env = FaultEnv {
            table: crate::forever(Box::new(IrqTable::new(31))),
            controller: &OK_CONTROLLER,
            msi,
            audit: audit_sink(),
            clock: &NoClock,
        };
        translation.serve_faults(&env, |_body| Some(0x77));
        assert_eq!(units(translation)[0].faults, heard);
    }
}

#[test]
fn a_stranded_unit_is_listed_after_those_translating_with_why() {
    use tairix_abi::sysinfo::{DmaFaultSignal, DmaUnitFamily, DmaUnitState};
    let (model, tree) = rig!(Behaviour::Correct);
    tree.add(&device_node(DEVICE, STREAM));
    let translation = Translation::start(
        vec![unit(model, Vec::new())],
        vec![
            Stranded {
                node: UNIT_NODE + 1,
                family: DmaUnitFamily::Smmuv3,
                refusal: Refusal::NoRegisters,
            },
            Stranded {
                node: UNIT_NODE + 2,
                family: DmaUnitFamily::Vtd,
                refusal: Refusal::Unit(IommuError::Hardware),
            },
            Stranded {
                node: UNIT_NODE + 3,
                family: DmaUnitFamily::Unmatched,
                refusal: Refusal::Unmatched,
            },
        ],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
        &mut |_, _| {},
    );
    // Every stranded kind decodes through the same fail-closed reader a
    // client uses, so the kernel never lists one the reader would refuse.
    let listed = units(&translation);
    assert_eq!(listed.len(), 4);
    assert_eq!(listed[0].state, DmaUnitState::Translating);
    assert_eq!(listed[1].node, UNIT_NODE + 1);
    assert_eq!(listed[1].state, DmaUnitState::NoRegisters);
    assert_eq!(listed[1].faults, DmaFaultSignal::None);
    assert_eq!(
        listed[1].family,
        DmaUnitFamily::Smmuv3,
        "the family is the one discovery matched, though the tree holds no such node now"
    );
    assert_eq!(
        (listed[2].state, listed[2].family),
        (DmaUnitState::Failed, DmaUnitFamily::Vtd)
    );
    assert_eq!(
        (listed[3].state, listed[3].family),
        (DmaUnitState::Unmatched, DmaUnitFamily::Unmatched)
    );
    let second = translation.unit_records(1, 1).unwrap();
    let second = tairix_abi::sysinfo::DmaUnitRecord::from_bytes(&second).unwrap();
    assert_eq!(second.node, UNIT_NODE + 1, "paged one by one");
}

#[test]
fn a_node_s_translation_state_and_its_group_s_holder_are_read_from_its_owner() {
    use tairix_abi::sysinfo::{DmaGroupRecord, DmaNodeRecord, DmaOwnerState};
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert!(translation.node_records(0, 8).unwrap().is_empty());
    translation
        .map(DEVICE, 4, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation
        .map(DEVICE, 4, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let node = DmaNodeRecord::from_bytes(&translation.node_records(0, 8).unwrap()).unwrap();
    assert_eq!(node.node, DEVICE);
    assert_eq!(node.unit, UNIT_NODE);
    assert_eq!(node.group, STREAM);
    assert_eq!(node.state, DmaOwnerState::Live);
    assert_eq!(node.generation, 4);
    assert_eq!(node.streams, 1);
    assert_eq!(node.mappings, 2);
    assert_eq!(node.mapped_bytes, 2 * PAGE);
    let group = DmaGroupRecord::from_bytes(&translation.group_records(0, 8).unwrap()).unwrap();
    assert_eq!(
        (group.unit, group.group, group.holder, group.generation),
        (UNIT_NODE, STREAM, DEVICE, 4)
    );
    assert!(translation.revoke(DEVICE, 4));
    let node = DmaNodeRecord::from_bytes(&translation.node_records(0, 8).unwrap()).unwrap();
    assert_eq!(node.state, DmaOwnerState::Ended);
    assert_eq!((node.mappings, node.mapped_bytes), (0, 0));
}

#[test]
fn a_fault_no_owner_holds_is_recorded_against_the_unit() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    assert_eq!(model.access(0x0018, PAGE, false), None);
    let sink = audit_sink();
    let mut budget = FaultBudget::new(FAULT_LIMITS, 0).unwrap();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(faults.len(), 1);
    assert_eq!(field(&faults[0], "unit"), Some("100"));
    assert_eq!(field(&faults[0], "node"), None);
    assert_eq!(field(&faults[0], "reason"), Some("blocked"));
}

#[test]
fn a_dead_driver_s_device_is_still_named_and_a_forgotten_node_s_is_not() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation.revoke(DEVICE, 1);
    let sink = audit_sink();
    let mut budget = FaultBudget::new(FAULT_LIMITS, 0).unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    tree.drop_node(DEVICE);
    assert!(translation.forget(DEVICE));
    assert_eq!(model.access(STREAM, 2 * PAGE, true), None);
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(field(&faults[0], "node"), Some("7"));
    assert_eq!(field(&faults[1], "node"), None);
}

#[test]
fn a_storm_silences_the_stream_marks_its_node_offline_and_is_recorded_once() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(
        tree.health_of(DEVICE),
        None,
        "an owner of a node no storm marked writes no health"
    );
    for page in 1..=5 {
        let _ = model.access(STREAM, page * PAGE, true);
    }
    let sink = audit_sink();
    let mut budget = FaultBudget::new(SMALL, 0).unwrap();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    assert_eq!(recorded(sink, AuditEvent::DmaTranslationFault).len(), 1);
    let storms = recorded(sink, AuditEvent::DmaTranslationStorm);
    assert_eq!(storms.len(), 1);
    assert_eq!(field(&storms[0], "outcome"), Some("silenced"));
    assert_eq!(field(&storms[0], "node"), Some("7"));
    assert_eq!(field(&storms[0], "suppressed"), Some("1"));
    assert!(model.silenced(STREAM));
    assert_eq!(tree.health_of(DEVICE), Some(FaultDomainState::Offline));
    assert_eq!(model.access(STREAM, PAGE, true), None);
    sink.clear();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    assert!(
        sink.snapshot().is_empty(),
        "a silenced stream raises nothing"
    );
    assert!(translation.revoke(DEVICE, 1));
    translation
        .map(DEVICE, 2, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(
        tree.health_of(DEVICE),
        Some(FaultDomainState::Healthy),
        "its next driver's stream is no storm's"
    );
}

/// A storm's Offline lasts as long as its silence: the owner's reset of a
/// device whose unit is inside it lifts both.
#[test]
fn a_reset_lifts_a_storm_s_offline_with_its_silence() {
    let (model, tree) = rig!(Behaviour::Inside);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    for page in 0..FAULT_LIMITS.storm {
        let _ = model.access(STREAM, (1 + u64::from(page) % 64) * PAGE, true);
        translation.drain_requested(0);
    }
    assert_eq!(recorded(sink, AuditEvent::DmaTranslationStorm).len(), 1);
    assert_eq!(tree.health_of(DEVICE), Some(FaultDomainState::Offline));
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(tree.health_of(DEVICE), Some(FaultDomainState::Healthy));
}

/// A storm the unit refuses to silence is recorded even once the unit's
/// share of the window is spent: containment failing is never anonymous.
#[test]
fn a_storm_left_uncontained_is_recorded_whatever_the_share() {
    let (model, tree) = rig!(Behaviour::RefusesSilence);
    let translation = started(model, tree, Vec::new());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    for page in 1..=5 {
        let _ = model.access(STREAM, page * PAGE, true);
    }
    let sink = audit_sink();
    let mut budget = FaultBudget::new(
        FaultLimits {
            unit_records: 1,
            ..SMALL
        },
        0,
    )
    .unwrap();
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    assert_eq!(recorded(sink, AuditEvent::DmaTranslationFault).len(), 1);
    let storms = recorded(sink, AuditEvent::DmaTranslationStorm);
    assert_eq!(storms.len(), 1, "past the share, yet recorded");
    assert_eq!(field(&storms[0], "outcome"), Some("refused"));
}

/// An adoption that fails puts the node's record back, so a revoked
/// generation still carves nothing, and leaves the stream's attribution with
/// the owner that holds it.
#[test]
fn a_failed_adoption_puts_the_revoked_predecessor_back() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    // Disagreeing groups on one stream, so only the unit can refuse it.
    tree.add(&grouped(9, STREAM, STREAM + 1));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(translation.revoke(DEVICE, 1));
    translation
        .map(9, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(
        translation.map(DEVICE, 2, 0, &[block(0xA000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::Translation),
        "another node's owner holds the stream"
    );
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0xA000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::DeviceGone),
        "the revoked generation is the record again"
    );
    assert_eq!(
        translation.node_of(0, STREAM),
        Some(9),
        "the refused adoption touched no attribution"
    );
}

struct OkController;

impl IrqController for OkController {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Ok(())
    }
}

static OK_CONTROLLER: OkController = OkController;

/// A port's one vector, counting each time it is given back.
struct OneVector {
    vector: MsiAllocation,
    released: core::sync::atomic::AtomicUsize,
}

impl OneVector {
    fn released(&self) -> usize {
        self.released.load(core::sync::atomic::Ordering::Relaxed)
    }
}

impl KernelMsiFacility for OneVector {
    fn allocate(&self) -> Result<MsiAllocation, Errno> {
        Ok(self.vector)
    }

    fn release(&self, allocation: &MsiAllocation) {
        assert_eq!(*allocation, self.vector, "only what was allocated");
        self.released
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

const LINE: u32 = 9;

/// A vector of the test's own, so the releases counted are its alone.
fn vector() -> &'static OneVector {
    crate::forever(Box::new(OneVector {
        vector: MsiAllocation::new(0xFEE0_0000, 0x41, LINE),
        released: core::sync::atomic::AtomicUsize::new(0),
    }))
}

fn serving(
    translation: Translation,
    msi: Option<&'static dyn KernelMsiFacility>,
) -> (&'static IrqTable, &'static TestSink, usize) {
    serving_through(translation, msi, &OK_CONTROLLER)
}

fn serving_through(
    translation: Translation,
    msi: Option<&'static dyn KernelMsiFacility>,
    controller: &'static (dyn IrqController + Sync),
) -> (&'static IrqTable, &'static TestSink, usize) {
    let translation: &'static Translation = crate::forever(Box::new(translation));
    let table: &'static IrqTable = crate::forever(Box::new(IrqTable::new(31)));
    let sink = audit_sink();
    let env = FaultEnv {
        table,
        controller,
        msi,
        audit: sink,
        clock: &NoClock,
    };
    let mut admitted = 0;
    translation.serve_faults(&env, |_body| {
        admitted += 1;
        Some(0x77)
    });
    (table, sink, admitted)
}

/// A controller that counts the lines re-armed through it.
#[derive(Default)]
struct Rearms(core::sync::atomic::AtomicUsize);

impl IrqController for Rearms {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Ok(())
    }

    fn rearm(&self, _line: u32) -> Result<(), MaskError> {
        self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

struct Spins;

impl crate::kthread::YieldHandle for Spins {
    fn yield_now(&mut self) {}

    fn park(&mut self) {}
}

/// A unit whose records never run out spends the window's drains; its
/// service then sleeps the window out with the line still masked, never
/// re-arming a line the unit may still assert.
#[test]
fn a_window_whose_drains_are_spent_is_slept_out_with_the_line_masked() {
    let (model, tree) = rig!(Behaviour::EndlessFaults);
    let translation: &'static Translation =
        crate::forever(Box::new(started(model, tree, Vec::new())));
    let table: &'static IrqTable = crate::forever(Box::new(IrqTable::new(31)));
    let controller: &'static Rearms = crate::forever(Box::new(Rearms::default()));
    let sink = audit_sink();
    let env = FaultEnv {
        table,
        controller,
        msi: Some(vector()),
        audit: sink,
        clock: &NoClock,
    };
    let mut bodies = Vec::new();
    translation.serve_faults(&env, |body| {
        bodies.push(body);
        Some(0x77)
    });
    let mut body = bodies.pop().expect("one unit served");
    body(&mut Spins);
    assert_eq!(
        controller.0.load(core::sync::atomic::Ordering::Relaxed),
        0,
        "no line re-armed while its window's drains are spent"
    );
}

#[test]
fn each_unit_s_fault_interrupt_is_routed_bound_to_the_kernel_and_served() {
    let (model, tree) = rig!(Behaviour::Correct);
    let msi = vector();
    let (table, sink, admitted) = serving(started(model, tree, Vec::new()), Some(msi));
    assert_eq!(admitted, 1);
    assert_eq!(msi.released(), 0, "held while it is served");
    assert_eq!(
        model.routed(),
        Some(tairix_kernel_iommu_api::FaultRoute::Message {
            address: 0xFEE0_0000,
            data: 0x41
        })
    );
    assert_eq!(table.owner_of_line(LINE), Some(FAULT_OWNER));
    assert!(recorded(sink, AuditEvent::DmaTranslationUnit).is_empty());
}

#[test]
fn a_unit_that_refuses_its_route_is_audited_and_its_line_released() {
    let (model, tree) = rig!(Behaviour::RefusesRoute);
    let msi = vector();
    let (table, sink, admitted) = serving(started(model, tree, Vec::new()), Some(msi));
    assert_eq!(admitted, 0);
    assert_eq!(table.owner_of_line(LINE), None);
    assert_eq!(msi.released(), 1, "told to stop, it gives its vector back");
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "outcome"), Some("faults_unrouted"));
    assert_eq!(field(&unit[0], "reason"), Some("refused"));
}

/// Serve `translation`'s one unit, admitting `admit` services, with a
/// vector of its own and the line `held` already bound to another owner.
fn served_once(
    translation: Translation,
    admit: bool,
    held: bool,
) -> (
    &'static OneVector,
    &'static TestSink,
    Vec<crate::kthread::KernelServiceBody>,
) {
    let translation: &'static Translation = crate::forever(Box::new(translation));
    let table: &'static IrqTable = crate::forever(Box::new(IrqTable::new(31)));
    if held {
        table
            .bind_kernel(
                LINE,
                None,
                tairix_kernel_sec::ProcessId(0x99),
                alloc::vec::Vec::new(),
            )
            .unwrap();
    }
    let msi = vector();
    let sink = audit_sink();
    let env = FaultEnv {
        table,
        controller: &OK_CONTROLLER,
        msi: Some(msi),
        audit: sink,
        clock: &NoClock,
    };
    let mut bodies = Vec::new();
    translation.serve_faults(&env, |body| {
        if admit {
            bodies.push(body);
            Some(0x77)
        } else {
            None
        }
    });
    if admit {
        let _ = table.release_for(FAULT_OWNER, &OK_CONTROLLER);
    }
    (msi, sink, bodies)
}

/// A vector no unit was told is the port's again at once; one a unit was
/// told comes back only once the unit is told to stop raising it, and a unit
/// that will not stop keeps it.
#[test]
fn a_unit_s_vector_comes_back_only_once_nothing_can_raise_it() {
    let (model, tree) = rig!(Behaviour::Correct);
    let (msi, sink, _) = served_once(started(model, tree, Vec::new()), true, true);
    assert_eq!(model.routed(), None, "never told");
    assert_eq!(msi.released(), 1);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("unbound"));

    let (model, tree) = rig!(Behaviour::Correct);
    let (msi, sink, _) = served_once(started(model, tree, Vec::new()), false, false);
    assert_eq!(model.routed(), None, "told to stop");
    assert_eq!(msi.released(), 1);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("not_admitted"));

    let (model, tree) = rig!(Behaviour::RefusesUnroute);
    let (msi, _, _) = served_once(started(model, tree, Vec::new()), false, false);
    assert!(model.routed().is_some(), "it will not stop");
    assert_eq!(msi.released(), 0, "so its vector is kept");
}

/// A service that can no longer wait on its interrupt tells its unit to stop
/// raising it, then gives its vector back, once however often it is run.
#[test]
fn a_service_that_can_no_longer_wait_stops_its_unit_and_gives_its_vector_back() {
    let (model, tree) = rig!(Behaviour::Correct);
    let (msi, sink, mut bodies) = served_once(started(model, tree, Vec::new()), true, false);
    assert!(model.routed().is_some());
    assert_eq!(msi.released(), 0);
    let mut body = bodies.pop().expect("one unit served");
    body(&mut Spins);
    body(&mut Spins);
    assert_eq!(model.routed(), None);
    assert_eq!(msi.released(), 1);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("unbound"));
}

/// Records each line it is asked to trigger, and gives an edge only where it
/// can.
struct Triggering {
    edge: bool,
    asked: SpinLock<Vec<(u32, tairix_kernel_irq::Trigger)>>,
}

impl IrqController for Triggering {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Ok(())
    }

    fn set_trigger(&self, line: u32, trigger: tairix_kernel_irq::Trigger) -> Result<(), MaskError> {
        self.asked.lock().push((line, trigger));
        if trigger == tairix_kernel_irq::Trigger::Edge && !self.edge {
            return Err(MaskError::Unsupported);
        }
        Ok(())
    }
}

const WIRED: WiredFaults = WiredFaults {
    line: 20,
    trigger: tairix_kernel_irq::Trigger::Edge,
    place: 1,
};

fn wired(model: &'static ModelUnit<'static>, tree: &'static Tree) -> Translation {
    Translation::started(
        vec![Unit {
            node: UNIT_NODE,
            unit: model,
            reserved: Vec::new(),
            faults: FaultSignal::Wired(WIRED),
            family: DmaUnitFamily::Vtd,
            counts: FaultCounts::default(),
            requested: RequestedFaults::default(),
        }],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    )
    .0
}

/// A unit whose node names a wired fault line is served on it, edge-triggered
/// as its node says, with no message the port need allocate.
#[test]
fn a_unit_naming_a_wired_fault_line_is_served_there() {
    let (model, tree) = rig!(Behaviour::Correct);
    let controller: &'static Triggering = crate::forever(Box::new(Triggering {
        edge: true,
        asked: SpinLock::new(Vec::new()),
    }));
    let (table, _, admitted) = serving_through(wired(model, tree), None, controller);
    assert_eq!(admitted, 1);
    assert_eq!(
        model.routed(),
        Some(tairix_kernel_iommu_api::FaultRoute::Wired { place: 1 })
    );
    assert_eq!(table.owner_of_line(WIRED.line), Some(FAULT_OWNER));
    assert_eq!(
        controller.asked.lock().as_slice(),
        [(WIRED.line, WIRED.trigger)]
    );
}

/// A wired line its controller cannot trigger as the node says would lose its
/// pulses, so the unit's faults stay unrouted and the line unbound.
#[test]
fn a_wired_fault_line_its_controller_cannot_trigger_is_unrouted() {
    let (model, tree) = rig!(Behaviour::Correct);
    let controller: &'static Triggering = crate::forever(Box::new(Triggering {
        edge: false,
        asked: SpinLock::new(Vec::new()),
    }));
    let (table, sink, admitted) = serving_through(wired(model, tree), None, controller);
    assert_eq!(admitted, 0);
    assert_eq!(model.routed(), None);
    assert_eq!(table.owner_of_line(WIRED.line), None);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("untriggerable"));
}

/// Has nothing to give any line.
struct Unactivating;

impl IrqController for Unactivating {
    fn mask(&self, _line: u32) -> Result<(), MaskError> {
        Ok(())
    }

    fn activate(&self, _line: u32) -> Result<(), tairix_kernel_irq::ActivationError> {
        Err(tairix_kernel_irq::ActivationError::Exhausted)
    }
}

/// A wired line its controller has nothing to give would never deliver, so
/// the unit's faults stay unrouted and the line unbound.
#[test]
fn a_wired_fault_line_its_controller_cannot_activate_is_unrouted() {
    static UNACTIVATING: Unactivating = Unactivating;
    let (model, tree) = rig!(Behaviour::Correct);
    let (table, sink, admitted) = serving_through(wired(model, tree), None, &UNACTIVATING);
    assert_eq!(admitted, 0);
    assert_eq!(model.routed(), None);
    assert_eq!(table.owner_of_line(WIRED.line), None);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("unactivated"));
}

/// A virtio-iommu function raises its faults on the line its node names, its
/// MSI-X table not consulted; else through its MSI-X entry; else nowhere the
/// kernel hears.
#[test]
fn a_virtio_function_raises_its_faults_where_it_can_be_heard() {
    let pci = DmaUnitFamily::VirtioPci;
    let unread = || -> Result<u16, IommuError> { panic!("read with a line named") };
    assert_eq!(
        fault_signal(pci, Some(WIRED), unread),
        Ok(FaultSignal::Wired(WIRED))
    );
    assert_eq!(fault_signal(pci, None, || Ok(1)), Ok(FaultSignal::Message));
    assert_eq!(fault_signal(pci, None, || Ok(0)), Ok(FaultSignal::Unheard));
    assert_eq!(
        fault_signal(pci, None, || Err(IommuError::Hardware)),
        Err(IommuError::Hardware)
    );
}

/// A virtio-mmio slot has its one line and no message to send, so a slot
/// whose node names no line is heard by nothing; every other family raises
/// a message instead.
#[test]
fn a_slot_naming_no_line_is_unheard_where_other_units_send_messages() {
    let unread = || -> Result<u16, IommuError> { panic!("no MSI-X table to read") };
    assert_eq!(
        fault_signal(DmaUnitFamily::VirtioMmio, None, unread),
        Ok(FaultSignal::Unheard)
    );
    assert_eq!(
        fault_signal(DmaUnitFamily::VirtioMmio, Some(WIRED), unread),
        Ok(FaultSignal::Wired(WIRED))
    );
    for family in [
        DmaUnitFamily::Vtd,
        DmaUnitFamily::AmdVi,
        DmaUnitFamily::Smmuv3,
        DmaUnitFamily::Riscv,
    ] {
        assert_eq!(fault_signal(family, None, unread), Ok(FaultSignal::Message));
    }
}

/// A unit nothing hears — no line the platform describes, no message it can
/// raise — has no line bound and no message allocated, and the reason is
/// recorded.
#[test]
fn a_unit_nothing_hears_has_its_faults_unrouted() {
    let (model, tree) = rig!(Behaviour::Correct);
    let controller: &'static Triggering = crate::forever(Box::new(Triggering {
        edge: true,
        asked: SpinLock::new(Vec::new()),
    }));
    let translation = Translation::started(
        vec![Unit {
            node: UNIT_NODE,
            unit: model,
            reserved: Vec::new(),
            faults: FaultSignal::Unheard,
            family: DmaUnitFamily::Vtd,
            counts: FaultCounts::default(),
            requested: RequestedFaults::default(),
        }],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    )
    .0;
    let (_, sink, admitted) = serving_through(translation, None, controller);
    assert_eq!(admitted, 0);
    assert_eq!(model.routed(), None);
    assert!(controller.asked.lock().is_empty());
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("no_line"));
}

/// A wired line another owner holds is not the kernel's to retrigger: the
/// unit's faults stay unrouted and the holder's line is left as it was.
#[test]
fn a_wired_fault_line_another_owner_holds_keeps_its_trigger() {
    let (model, tree) = rig!(Behaviour::Correct);
    let controller: &'static Triggering = crate::forever(Box::new(Triggering {
        edge: true,
        asked: SpinLock::new(Vec::new()),
    }));
    let translation: &'static Translation = crate::forever(Box::new(wired(model, tree)));
    let table: &'static IrqTable = crate::forever(Box::new(IrqTable::new(31)));
    let holder = tairix_kernel_sec::ProcessId(0x99);
    table
        .bind_kernel(WIRED.line, None, holder, alloc::vec::Vec::new())
        .unwrap();
    let sink = audit_sink();
    let env = FaultEnv {
        table,
        controller,
        msi: None,
        audit: sink,
        clock: &NoClock,
    };
    translation.serve_faults(&env, |_body| Some(0x77));
    assert!(controller.asked.lock().is_empty(), "no trigger changed");
    assert_eq!(table.owner_of_line(WIRED.line), Some(holder));
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("unbound"));
}

/// The line a unit's node names for its faults is the interrupt at the place
/// the node states, with that interrupt's trigger.
#[test]
fn a_unit_s_fault_line_is_the_interrupt_at_the_place_its_node_states() {
    let mut node = HwNode::new(UNIT_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Iommu);
    node.push_resource(HwResource::irq_at(106, 0)).unwrap();
    node.push_resource(HwResource::edge_irq_at(109, 3)).unwrap();
    assert_eq!(WiredFaults::of(&node), None, "no place stated");
    node.push_resource(HwResource::property(HwProperty::FaultInterrupt, 3))
        .unwrap();
    assert_eq!(
        WiredFaults::of(&node),
        Some(WiredFaults {
            line: 109,
            trigger: tairix_kernel_irq::Trigger::Edge,
            place: 3,
        })
    );
    let mut stray = HwNode::new(UNIT_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Iommu);
    stray.push_resource(HwResource::irq_at(106, 0)).unwrap();
    stray
        .push_resource(HwResource::property(HwProperty::FaultInterrupt, 1))
        .unwrap();
    assert_eq!(WiredFaults::of(&stray), None, "a place with no line");
}

#[test]
fn a_port_with_no_kernel_vector_leaves_every_unit_s_faults_unrouted() {
    let (model, tree) = rig!(Behaviour::Correct);
    let (_, sink, admitted) = serving(started(model, tree, Vec::new()), None);
    assert_eq!(admitted, 0);
    let unit = recorded(sink, AuditEvent::DmaTranslationUnit);
    assert_eq!(field(&unit[0], "reason"), Some("no_vector"));
}

/// A free the unit could not confirm is recorded, once per owner however
/// often the driver retries it.
#[test]
fn an_unconfirmed_free_is_audited_once_per_owner() {
    let (model, tree) = rig!(Behaviour::UnconfirmedSync);
    tree.add(&device_node(DEVICE, STREAM));
    let sink = audit_sink();
    let (translation, _) = Translation::started(
        vec![unit(model, Vec::new())],
        vec![REGISTERS],
        tree,
        sink,
        None,
    );
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    for _ in 0..3 {
        assert_eq!(
            translation.unmap(DEVICE, 1, 0, iova),
            Err(DmaError::Unconfirmed)
        );
    }
    let unconfirmed = recorded(sink, AuditEvent::DmaTranslationUnconfirmed);
    assert_eq!(unconfirmed.len(), 1);
    assert_eq!(field(&unconfirmed[0], "node"), Some("7"));
    assert_eq!(field(&unconfirmed[0], "generation"), Some("1"));
}

/// A firmware window on `stream`.
fn firmware_window(stream: u32) -> IommuReservedWindow {
    IommuReservedWindow::new(stream, 0x7B80_0000, 0x10_0000, ReservedAccess::ReadWrite).unwrap()
}

#[test]
fn an_owner_s_function_masters_once_its_domain_is_attached() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let audit = audit_sink();
    let translation = started_with(model, tree, Vec::new(), Some(port), audit);
    assert!(port.calls().is_empty(), "nothing masters before an owner");
    with_log_level(Level::Info, || {
        translation
            .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
            .unwrap();
        translation
            .map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
            .unwrap();
    });
    let calls = port.calls();
    assert_eq!(calls.len(), 1, "granted once, at the owner's first carve");
    assert_eq!((&calls[0].0, calls[0].1), (&streams(STREAM), true));
    assert!(calls[0].2.is_some(), "its domain held the stream first");
    let granted = recorded(audit, AuditEvent::DmaBusMaster);
    assert_eq!(granted.len(), 1);
    assert_eq!(field(&granted[0], "node"), Some("7"));
    assert_eq!(field(&granted[0], "master"), Some("on"));
    assert_eq!(field(&granted[0], "outcome"), Some("applied"));
}

#[test]
fn an_owner_s_function_stops_mastering_before_its_domain_is_destroyed() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let audit = audit_sink();
    let translation = started_with(model, tree, Vec::new(), Some(port), audit);
    with_log_level(Level::Info, || {
        translation
            .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
            .unwrap();
        assert!(translation.revoke(DEVICE, 1));
    });
    let calls = port.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((&calls[1].0, calls[1].1), (&streams(STREAM), false));
    assert_eq!(
        calls[1].2, calls[0].2,
        "stopped while its own domain still held the stream"
    );
    assert_eq!(model.attached(STREAM), None, "then blocked");
    let records = recorded(audit, AuditEvent::DmaBusMaster);
    assert_eq!(field(&records[1], "master"), Some("off"));
}

#[test]
fn a_predecessor_stops_mastering_before_its_successor_masters() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(model, tree, Vec::new(), Some(port), audit_sink());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    translation
        .map(DEVICE, 2, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let calls = port.calls();
    let order: Vec<bool> = calls.iter().map(|call| call.1).collect();
    assert_eq!(order, [true, false, true]);
    assert_eq!(
        calls[1].2, calls[0].2,
        "the predecessor stopped in its domain"
    );
    assert_ne!(calls[2].2, calls[0].2, "the successor masters in its own");
    let generations: Vec<u64> = calls.iter().map(|call| call.3).collect();
    assert_eq!(generations, [1, 1, 2], "each change names its owner");
}

#[test]
fn a_removed_node_s_function_stops_mastering() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(model, tree, Vec::new(), Some(port), audit_sink());
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    tree.drop_node(DEVICE);
    assert!(translation.forget(DEVICE));
    let calls = port.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((&calls[1].0, calls[1].1), (&streams(STREAM), false));
}

#[test]
fn an_unconfirmed_end_stops_mastering_and_no_successor_masters_again() {
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let port = Port::new(model, Vec::new());
    let audit = audit_sink();
    let translation = started_with(model, tree, Vec::new(), Some(port), audit);
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(!translation.revoke(DEVICE, 1));
    assert_eq!(
        translation.map(DEVICE, 2, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::Translation)
    );
    let order: Vec<bool> = port.calls().iter().map(|call| call.1).collect();
    assert_eq!(order, [true, false]);
    let unconfirmed = recorded(audit, AuditEvent::DmaTranslationUnconfirmed);
    assert_eq!(unconfirmed.len(), 1, "the end is audited once");
    assert_eq!(field(&unconfirmed[0], "generation"), Some("1"));
}

#[test]
fn a_failed_adoption_never_masters() {
    // Adopting the stream gives up its firmware domain first; a block the
    // unit cannot confirm fails the adoption.
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let port = Port::new(model, Vec::new());
    let translation = started_with(
        model,
        tree,
        vec![firmware_window(STREAM)],
        Some(port),
        audit_sink(),
    );
    assert!(translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .is_err());
    assert!(port.calls().is_empty());
}

#[test]
fn a_stream_firmware_keeps_a_window_for_keeps_mastering_past_its_owner() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(
        model,
        tree,
        vec![firmware_window(STREAM)],
        Some(port),
        audit_sink(),
    );
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(translation.revoke(DEVICE, 1));
    let order: Vec<bool> = port.calls().iter().map(|call| call.1).collect();
    assert_eq!(order, [true], "firmware masters it again");
}

#[test]
fn a_node_that_leaves_as_its_first_carve_is_made_is_never_attached() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(model, tree, Vec::new(), Some(port), audit_sink());
    tree.vanish
        .store(true, core::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        translation.map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::DeviceGone)
    );
    assert_eq!(model.attached(STREAM), None);
    assert!(port.calls().is_empty());
}

#[test]
fn take_over_counts_the_functions_still_mastering_without_a_firmware_window() {
    let (model, tree) = rig!(Behaviour::Correct);
    tree.add(&device_node(DEVICE, STREAM));
    let port = Port::new(model, vec![STREAM, 0x0018]);
    let audit = audit_sink();
    let (_translation, outcomes) = Translation::started(
        vec![unit(model, vec![firmware_window(0x0018)])],
        vec![REGISTERS],
        tree,
        audit,
        Some(Mastering::new(port, audit)),
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Translating(
                Quiesced {
                    stopped: 1,
                    refused: 0,
                },
                tairix_kernel_iommu_api::Tables::Walked(tairix_kernel_iommu_api::Stage::Second),
            )
        )]
    );
}

#[test]
fn a_refused_unit_s_functions_are_all_stopped_and_master_nothing() {
    let (model, tree) = rig!(Behaviour::Correct);
    tree.add(&device_node(DEVICE, STREAM));
    let port = Port::new(model, vec![STREAM, 0x0018]);
    let audit = audit_sink();
    let mut outcomes = Vec::new();
    let translation = Translation::start(
        Vec::new(),
        vec![Stranded {
            node: UNIT_NODE,
            family: DmaUnitFamily::Unmatched,
            refusal: Refusal::Unmatched,
        }],
        vec![REGISTERS],
        tree,
        audit,
        Some(Mastering::new(port, audit)),
        &mut |node, outcome| outcomes.push((node, outcome)),
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Stranded(
                Refusal::Unmatched,
                Quiesced {
                    stopped: 2,
                    refused: 0,
                }
            )
        )],
        "no window is kept for anything behind a unit that translates nothing"
    );
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Stranded {
            unit: Some(UNIT_NODE)
        }
    );
    assert!(translation.strands());
}

#[test]
fn a_unit_that_will_not_enable_stops_what_its_firmware_windows_kept() {
    let (model, tree) = rig!(Behaviour::RefusesEnable);
    tree.add(&device_node(DEVICE, STREAM));
    let port = Port::new(model, vec![STREAM, 0x0018]);
    let audit = audit_sink();
    let (translation, outcomes) = Translation::started(
        vec![unit(model, vec![firmware_window(0x0018)])],
        vec![REGISTERS],
        tree,
        audit,
        Some(Mastering::new(port, audit)),
    );
    assert_eq!(
        outcomes,
        [(
            UNIT_NODE,
            UnitOutcome::Stranded(
                Refusal::Unit(IommuError::Hardware),
                Quiesced {
                    stopped: 3,
                    refused: 0,
                }
            )
        )],
        "the one stopped at take-over, then both again with no window kept"
    );
    assert_eq!(translation.units(), 0);
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Stranded {
            unit: Some(UNIT_NODE)
        }
    );
}

const SIBLING: u32 = 8;
const SIBLING_STREAM: u32 = STREAM + 1;
const ALIAS: u32 = 0x0200;

/// `node`, given `alias` as a further stream its DMA arrives as.
fn aliased(mut node: HwNode, alias: u32) -> HwNode {
    node.push_resource(HwResource::iommu_alias(
        IommuStreams::new(UNIT_NODE, alias, 1).unwrap(),
    ))
    .unwrap();
    node
}

#[test]
fn an_alias_is_translated_through_its_owner_s_domain() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.drop_node(DEVICE);
    tree.add(&aliased(device_node(DEVICE, STREAM), ALIAS));
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(ALIAS, iova, true), Some(0x8000_0000));
    assert_eq!(model.attached(ALIAS), model.attached(STREAM));
    assert!(translation.revoke(DEVICE, 1));
    assert_eq!(model.attached(ALIAS), None, "blocked with the rest");
}

#[test]
fn a_stream_named_twice_is_attached_once() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.drop_node(DEVICE);
    tree.add(&aliased(device_node(DEVICE, STREAM), STREAM));
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(model.access(STREAM, iova, false), Some(0x8000_0000));
}

#[test]
fn a_group_takes_one_owner_at_a_time() {
    let (model, tree) = rig!(Behaviour::Correct);
    let audit = audit_sink();
    let translation = started_with(model, tree, Vec::new(), None, audit);
    tree.add(&grouped(SIBLING, SIBLING_STREAM, STREAM));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    with_log_level(Level::Info, || {
        for _ in 0..3 {
            assert_eq!(
                translation.map(
                    SIBLING,
                    2,
                    0,
                    &[block(0x9000_0000)],
                    0,
                    DmaAccess::ReadWrite
                ),
                Err(DmaError::GroupBusy)
            );
        }
    });
    assert_eq!(model.attached(SIBLING_STREAM), None, "nothing attached");
    let refused = recorded(audit, AuditEvent::DmaGroupRefused);
    assert_eq!(refused.len(), 1, "a driver retrying cannot flood the log");
    for (key, value) in [
        ("node", "8"),
        ("generation", "2"),
        ("group", "16"),
        ("holder", "7"),
    ] {
        assert_eq!(field(&refused[0], key), Some(value), "{key}");
    }

    assert!(translation.revoke(DEVICE, 1));
    let iova = translation
        .map(
            SIBLING,
            2,
            0,
            &[block(0x9000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(model.access(SIBLING_STREAM, iova, false), Some(0x9000_0000));
    assert_eq!(
        model.attached(STREAM),
        None,
        "a member the owner was not loaded for stays blocked"
    );
    assert_eq!(
        translation.map(DEVICE, 3, 0, &[block(0xA000_0000)], 0, DmaAccess::ReadWrite),
        Err(DmaError::GroupBusy),
        "the first node's next driver waits its turn"
    );
}

#[test]
fn a_forgotten_owner_frees_its_group_for_another_node() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&grouped(SIBLING, SIBLING_STREAM, STREAM));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    tree.drop_node(DEVICE);
    assert!(translation.forget(DEVICE));
    translation
        .map(
            SIBLING,
            2,
            0,
            &[block(0x9000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
}

#[test]
fn the_kernel_s_device_keeps_its_group_from_every_driver() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&grouped(SIBLING, SIBLING_STREAM, STREAM));
    translation
        .map(
            DEVICE,
            KERNEL_OWNER,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(
        translation.map(
            SIBLING,
            1,
            0,
            &[block(0x9000_0000)],
            0,
            DmaAccess::ReadWrite
        ),
        Err(DmaError::KernelOwned)
    );
}

#[test]
fn an_unconfirmed_end_keeps_its_group_from_every_other_node() {
    let (model, tree) = rig!(Behaviour::UnconfirmedBlock);
    let translation = started(model, tree, Vec::new());
    tree.add(&grouped(SIBLING, SIBLING_STREAM, STREAM));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(!translation.revoke(DEVICE, 1));
    assert_eq!(
        translation.map(
            SIBLING,
            2,
            0,
            &[block(0x9000_0000)],
            0,
            DmaAccess::ReadWrite
        ),
        Err(DmaError::Translation)
    );
}

#[test]
fn a_node_without_exactly_one_group_on_its_unit_carves_nothing() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let mut ungrouped = HwNode::new(20, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
    ungrouped
        .push_resource(HwResource::iommu_stream(
            IommuStreams::new(UNIT_NODE, 0x30, 1).unwrap(),
        ))
        .unwrap();
    let mut twice = grouped(21, 0x31, 0x31);
    twice
        .push_resource(HwResource::iommu_group_member(IommuGroup::new(
            UNIT_NODE, 0x32,
        )))
        .unwrap();
    let mut astray = grouped(22, 0x33, 0x33);
    astray
        .push_resource(HwResource::iommu_alias(
            IommuStreams::new(UNIT_NODE + 1, 0x34, 1).unwrap(),
        ))
        .unwrap();
    for node in [&ungrouped, &twice, &astray] {
        tree.add(node);
        assert_eq!(
            translation.dma_path(node.id()),
            DmaPath::Translated {
                output_limit: model.profile().reach.output_limit(),
                inside: false
            },
            "behind the unit all the same"
        );
        assert_eq!(
            translation.map(
                node.id(),
                1,
                0,
                &[block(0x8000_0000)],
                0,
                DmaAccess::ReadWrite
            ),
            Err(DmaError::Translation)
        );
    }
    assert_eq!(model.domains(), 0);
}

#[test]
fn a_fault_on_an_alias_is_laid_against_the_owner_that_attached_it() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.drop_node(DEVICE);
    tree.add(&aliased(device_node(DEVICE, STREAM), ALIAS));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let sink = audit_sink();
    let mut budget = FaultBudget::new(FAULT_LIMITS, 0).unwrap();
    assert_eq!(model.access(ALIAS, PAGE, true), None);
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    tree.drop_node(DEVICE);
    assert!(translation.forget(DEVICE));
    assert_eq!(model.access(ALIAS, PAGE, true), None);
    translation.drain_pass(0, &mut budget, sink, &NoClock);
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(field(&faults[0], "node"), Some("7"));
    assert_eq!(field(&faults[1], "node"), None, "forgotten with its node");
}

#[test]
fn an_owner_masters_its_own_functions_never_through_an_alias() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(model, tree, Vec::new(), Some(port), audit_sink());
    tree.drop_node(DEVICE);
    tree.add(&aliased(device_node(DEVICE, STREAM), ALIAS));
    translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(translation.revoke(DEVICE, 1));
    let named: Vec<Named> = port.calls().into_iter().map(|call| call.0).collect();
    assert_eq!(named, [streams(STREAM), streams(STREAM)]);
}

/// A parent and the child it published for one device share its function.
/// The child's driver, admitted later, owns the group first; when it ends, the
/// parent's driver takes the group, and its grant must outrank the child's
/// withdrawal though its generation is the older.
#[test]
fn owners_change_a_shared_function_in_the_order_they_began() {
    let (model, tree) = rig!(Behaviour::Correct);
    let port = Port::new(model, Vec::new());
    let translation = started_with(model, tree, Vec::new(), Some(port), audit_sink());
    tree.add(&device_node(SIBLING, STREAM));
    translation
        .map(
            SIBLING,
            7,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert!(translation.revoke(SIBLING, 7));
    translation
        .map(DEVICE, 5, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let calls = port.calls();
    let order: Vec<(bool, u64)> = calls.iter().map(|call| (call.1, call.3)).collect();
    assert_eq!(order.len(), 3);
    assert_eq!((order[0].0, order[1].0, order[2].0), (true, false, true));
    assert_eq!(
        order[0].1, order[1].1,
        "the child's on and off are one owner's"
    );
    assert!(
        order[2].1 > order[1].1,
        "the parent began after the child ended"
    );
}

/// Owners published together hold room for every stream each will attach,
/// so laying their streams at their nodes' doors allocates nothing, whatever
/// order their adoptions end in.
#[test]
fn owners_published_together_attach_their_streams_without_allocating() {
    let mut owners = Owners {
        nodes: HashMap::with_hasher(BuildFastHash::new()),
        groups: HashMap::with_hasher(BuildFastHash::new()),
        streams: HashMap::with_hasher(BuildFastHash::new()),
        awaited: 0,
    };
    let owner = |node: u32, first: u32| {
        Arc::new(Owner {
            generation: 1,
            node,
            identity: Identity {
                unit: 0,
                group: node,
                requester: ArrayVec::new(),
                aliases: ArrayVec::new(),
                doorbells: ArrayVec::new(),
            },
            streams: (first..first + 8).collect(),
            epoch: 0,
            state: SpinLock::new(OwnerState::Adopting),
            unconfirmed: AtomicBool::new(false),
            refused: AtomicU64::new(NONE_REFUSED),
        })
    };
    let (first, second, failed) = (owner(1, 0), owner(2, 100), owner(3, 200));
    for published in [&first, &second, &failed] {
        assert_eq!(owners.publish(published, None, None), Ok(true));
    }
    owners.restore(&failed, None, None);
    let room = owners.streams.capacity();
    owners.attached(&second);
    owners.attached(&first);
    assert_eq!(owners.streams.capacity(), room, "an attach allocated");
    assert_eq!((owners.streams.len(), owners.awaited), (16, 0));
}

/// A holder whose adoption failed holds its group for no one: before its
/// records are put back a sibling's owner finds the group free, and the
/// kernel's own and an unconfirmed holder never do.
#[test]
fn a_holder_whose_adoption_failed_leaves_its_group_free() {
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    let holder = |generation: u64, state: OwnerState| Owner {
        generation,
        node: DEVICE,
        identity: Identity {
            unit: 0,
            group: STREAM,
            requester: ArrayVec::new(),
            aliases: ArrayVec::new(),
            doorbells: ArrayVec::new(),
        },
        streams: Vec::new(),
        epoch: 0,
        state: SpinLock::new(state),
        unconfirmed: AtomicBool::new(false),
        refused: AtomicU64::new(NONE_REFUSED),
    };
    let failed = holder(1, OwnerState::Unadopted(DmaError::Translation));
    assert_eq!(translation.free(&failed, SIBLING, 2), Ok(()));
    let unconfirmed = holder(1, OwnerState::Revoked { confirmed: false });
    assert_eq!(
        translation.free(&unconfirmed, SIBLING, 2),
        Err(DmaError::Translation)
    );
    let kernel = holder(KERNEL_OWNER, OwnerState::Adopting);
    assert_eq!(
        translation.free(&kernel, SIBLING, 2),
        Err(DmaError::KernelOwned)
    );
}

/// Records, for each event written, whether `holder`'s lock was held then.
struct HeldWitness {
    holder: SpinLock<Option<Arc<Owner>>>,
    held: SpinLock<Vec<bool>>,
}

impl Sink for HeldWitness {
    fn write_event(&self, _event: &tairix_log::Event<'_>) {
        if let Some(holder) = self.holder.lock().as_ref() {
            self.held.lock().push(holder.state.is_locked());
        }
    }
}

/// A group's live holder refuses a sibling's owner, and the refusal is
/// audited once the holder's lock is let go, so it never holds up the
/// holder's own maps and unmaps.
#[test]
fn a_refused_group_is_audited_with_its_holder_let_go() {
    let (model, tree) = rig!(Behaviour::Correct);
    let witness: &'static HeldWitness = crate::forever(Box::new(HeldWitness {
        holder: SpinLock::new(None),
        held: SpinLock::new(Vec::new()),
    }));
    tree.add(&device_node(DEVICE, STREAM));
    let (translation, _) = Translation::started(
        vec![unit(model, Vec::new())],
        vec![REGISTERS],
        tree,
        witness,
        None,
    );
    let live = Arc::new(Owner {
        generation: 1,
        node: DEVICE,
        identity: Identity {
            unit: 0,
            group: STREAM,
            requester: ArrayVec::new(),
            aliases: ArrayVec::new(),
            doorbells: ArrayVec::new(),
        },
        streams: Vec::new(),
        epoch: 0,
        state: SpinLock::new(OwnerState::Adopting),
        unconfirmed: AtomicBool::new(false),
        refused: AtomicU64::new(NONE_REFUSED),
    });
    *witness.holder.lock() = Some(Arc::clone(&live));
    assert_eq!(
        translation.free(&live, SIBLING, 2),
        Err(DmaError::GroupBusy)
    );
    assert_eq!(*witness.held.lock(), [false]);
}

/// Remapping is built on every unit before an entry is made, its entries
/// deliver once it is enabled, and only then is the machine said to remap.
#[test]
fn interrupts_are_remapped_through_the_unit_once_every_entry_is_made() {
    use tairix_kernel_iommu_api::conformance::InterruptProbe;

    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, vec![]);
    let target = InterruptTarget {
        vector: 0x51,
        destination: 0,
        level: false,
    };
    assert_eq!(
        translation.remap(UNIT_NODE, InterruptSource::Requester(0x10), target),
        Err(RemapError::UnknownUnit),
        "nothing is remapped before the tables are built"
    );
    assert!(translation.extended());
    translation.prepare(false, 64).unwrap();
    assert_eq!(
        translation.remap(UNIT_NODE + 1, InterruptSource::Requester(0x10), target),
        Err(RemapError::UnknownUnit)
    );
    let entry = translation
        .remap(UNIT_NODE, InterruptSource::Requester(0x10), target)
        .unwrap();
    assert!(!model.remapping());
    translation.enable().unwrap();
    assert!(model.remapping());
    let remapped = entry.remapped;
    assert_eq!(
        model.interrupt(0x10, remapped.address, remapped.data),
        Some(target)
    );
    translation.release(entry);
    assert_eq!(
        model.interrupt(0x10, remapped.address, remapped.data),
        None,
        "a released entry raises nothing"
    );
}

/// A unit that cannot turn remapping on turns it back off at every unit
/// that could, so no device is left refused its compatibility interrupts.
#[test]
fn a_machine_remaps_whole_or_not_at_all() {
    use tairix_kernel_iommu_api::conformance::InterruptProbe;

    let (willing, tree) = rig!(Behaviour::Correct);
    let (refusing, _) = rig!(Behaviour::RefusesRemapping);
    let (translation, _) = Translation::started(
        vec![
            unit(willing, Vec::new()),
            Unit {
                node: UNIT_NODE + 1,
                unit: refusing,
                reserved: Vec::new(),
                faults: FaultSignal::Message,
                family: DmaUnitFamily::Vtd,
                counts: FaultCounts::default(),
                requested: RequestedFaults::default(),
            },
        ],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    );
    translation.prepare(false, 64).unwrap();
    assert_eq!(
        translation.enable(),
        Err(RemapError::Unit(IommuError::Hardware))
    );
    assert!(!willing.remapping() && !refusing.remapping());
    assert!(
        willing.interrupt(0x10, 0xFEE0_0000, 0x41).is_some(),
        "the unit that had turned remapping on refuses compatibility interrupts"
    );
}

#[test]
fn a_machine_with_no_translating_unit_does_not_remap() {
    let (_, tree) = rig!(Behaviour::Correct);
    let (translation, _) = Translation::started(vec![], vec![], tree, audit_sink(), None);
    assert!(!translation.extended(), "no unit to remap with");
    assert_eq!(translation.prepare(false, 64), Err(RemapError::Unsupported));
    assert_eq!(translation.enable(), Err(RemapError::UnknownUnit));
}

/// A unit the kernel discovered but does not drive passes its devices'
/// forged messages, so the machine keeps compatibility delivery even though
/// the unit it does drive could remap.
#[test]
fn a_stranded_unit_keeps_the_whole_machine_unremapped() {
    let (model, tree) = rig!(Behaviour::Correct);
    tree.add(&device_node(DEVICE, STREAM));
    let refused = vec![Stranded {
        node: UNIT_NODE + 1,
        family: DmaUnitFamily::Unmatched,
        refusal: Refusal::Unmatched,
    }];
    let mut outcomes = Vec::new();
    let translation = Translation::start(
        vec![unit(model, Vec::new())],
        refused,
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
        &mut |node, outcome| outcomes.push((node, outcome)),
    );
    assert_eq!(
        outcomes,
        [
            (
                UNIT_NODE + 1,
                UnitOutcome::Stranded(Refusal::Unmatched, Quiesced::default())
            ),
            (
                UNIT_NODE,
                UnitOutcome::Translating(
                    Quiesced::default(),
                    tairix_kernel_iommu_api::Tables::Walked(tairix_kernel_iommu_api::Stage::Second),
                )
            ),
        ]
    );
    assert!(translation.strands());
    assert!(!translation.extended());
    assert_eq!(translation.prepare(false, 64), Err(RemapError::Unsupported));
    assert!(!model.remapping());
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Translated {
            output_limit: model.profile().reach.output_limit(),
            inside: false
        }
    );
}

/// What a batch's release was handed, carve by carve.
struct Released(std::sync::Mutex<Vec<Vec<FrameBlock>>>);

impl Released {
    const fn new() -> Self {
        Self(std::sync::Mutex::new(Vec::new()))
    }

    fn release(&self) -> impl Fn(&[FrameBlock]) + Sync + '_ {
        |blocks| self.0.lock().unwrap().push(blocks.to_vec())
    }

    fn carves(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// A rig of its own on every call, for a test that loops over several.
fn fresh_rig() -> (&'static ModelUnit<'static>, &'static Tree) {
    let frames: &'static tairix_kernel_iommu_api::hostmem::HostFrames = crate::forever(Box::new(
        tairix_kernel_iommu_api::hostmem::HostFrames::new(0x1_0000_0000),
    ));
    (
        crate::forever(Box::new(ModelUnit::new(frames, Behaviour::Correct))),
        crate::forever(Box::new(Tree::new())),
    )
}

fn chunks(phys: u64) -> Chunks {
    let mut blocks = Chunks::new();
    blocks.try_push(block(phys)).unwrap();
    blocks
}

/// Map a page carve for `node`'s owner at `phys` and free it into the batch,
/// answering its IOVA.
fn deferred_carve(translation: &Translation, node: u32, phys: u64) -> u64 {
    let iova = translation
        .map(
            node,
            1,
            FIRST_CONTEXT,
            &[block(phys)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let mut blocks = chunks(phys);
    assert_eq!(
        translation.defer_free(node, 1, FIRST_CONTEXT, iova, &mut blocks),
        Ok(true)
    );
    assert!(blocks.is_empty(), "the batch took the blocks");
    iova
}

/// A carve its owner frees leaves the tables at once, keeps its IOVA, and its
/// frames wait for the batch's window before one invalidation confirms them
/// all gone.
#[test]
fn a_freed_carve_waits_for_its_batch_and_is_released_once_confirmed() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&device_node(DEVICE, STREAM));
    translation.open_batch(u64::MAX);
    let released = Released::new();
    let carves: Vec<u64> = (0..5)
        .map(|i| deferred_carve(&translation, DEVICE, 0x8000_0000 + i * PAGE))
        .collect();
    for &iova in &carves {
        assert_eq!(model.access(STREAM, iova, true), None, "out of the tables");
    }
    let later = translation
        .map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert!(
        !carves.contains(&later),
        "no IOVA is reused before it is confirmed gone"
    );
    let now = crate::waitq::wait_now_ns().unwrap();
    let syncs = model.syncs();
    assert_eq!(
        translation.flush_due(now, &released.release()),
        Some(now + BATCH_WINDOW_NS)
    );
    assert_eq!(
        released.carves(),
        0,
        "nothing is freed before its window closes"
    );
    assert_eq!(
        translation.flush_due(now + BATCH_WINDOW_NS, &released.release()),
        None
    );
    assert_eq!(released.carves(), 5);
    assert_eq!(model.syncs(), syncs + 1, "one invalidation for the batch");
}

/// A full batch is due at once, and a carve the batch has no room for is left
/// mapped, for the caller to confirm alone.
#[test]
fn a_full_batch_is_due_at_once_and_a_carve_past_it_is_declined() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&device_node(DEVICE, STREAM));
    translation.open_batch(u64::MAX);
    for i in 0..BATCH_CARVES as u64 {
        deferred_carve(&translation, DEVICE, 0x8000_0000 + i * PAGE);
    }
    let past = translation
        .map(DEVICE, 1, 0, &[block(0x9000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let mut blocks = chunks(0x9000_0000);
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, past, &mut blocks),
        Ok(false)
    );
    assert_eq!(blocks.len(), 1, "a declined carve keeps its blocks");
    assert!(
        model.access(STREAM, past, true).is_some(),
        "and its mapping"
    );
    assert_eq!(translation.unmap(DEVICE, 1, 0, past), Ok(()));
    let released = Released::new();
    let now = crate::waitq::wait_now_ns().unwrap();
    assert_eq!(translation.flush_due(now, &released.release()), None);
    assert_eq!(released.carves(), BATCH_CARVES);
}

/// A batch holds back no more memory than its budget, and none at all before
/// a flusher serves it.
#[test]
fn a_carve_past_the_budget_or_before_a_flusher_serves_is_declined() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&device_node(DEVICE, STREAM));
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let mut blocks = chunks(0x8000_0000);
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, iova, &mut blocks),
        Ok(false)
    );
    translation.open_batch(PAGE - 1);
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, iova, &mut blocks),
        Ok(false)
    );
    assert!(
        model.access(STREAM, iova, true).is_some(),
        "a declined carve is still mapped"
    );
    assert_eq!(Translation::batch_budget(1 << 30), 4 << 20);
}

/// A carve the batch could not take, because its owner no longer maps it,
/// gives back the room it was lent; one named by a context its owner has none
/// of is not taken from the first.
#[test]
fn a_carve_the_batch_cannot_take_returns_its_room() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let translation = started(model, tree, Vec::new());
    tree.add(&device_node(DEVICE, STREAM));
    tree.add(&device_node(DEVICE + 1, STREAM + 1));
    translation.open_batch(u64::MAX);
    let mut blocks = chunks(0x8000_0000);
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, iova + PAGE, &mut blocks),
        Ok(false)
    );
    assert_eq!(
        translation.defer_free(DEVICE, 1, FIRST_CONTEXT + 1, iova, &mut blocks),
        Ok(false)
    );
    assert!(
        model.access(STREAM, iova, true).is_some(),
        "the first context's carve is still mapped"
    );
    assert!(translation.revoke(DEVICE, 1));
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, iova, &mut blocks),
        Ok(false)
    );
    for i in 0..BATCH_CARVES as u64 {
        deferred_carve(&translation, DEVICE + 1, 0x8800_0000 + i * PAGE);
    }
}

/// A carve whose owner's end was confirmed is released with the batch; one
/// whose owner's end, or whose batch, the unit could not confirm is kept.
#[test]
fn only_carves_an_invalidation_confirmed_gone_are_released() {
    for (behaviour, revoke, released_carves) in [
        (Behaviour::Correct, true, 1),
        (Behaviour::UnconfirmedBlock, true, 0),
        (Behaviour::UnconfirmedSync, false, 0),
    ] {
        let _ = crate::test_boot::claim_scheduler();
        let (model, tree) = fresh_rig();
        let sink = audit_sink();
        let translation = started_with(model, tree, Vec::new(), None, sink);
        tree.add(&device_node(DEVICE, STREAM));
        translation.open_batch(u64::MAX);
        deferred_carve(&translation, DEVICE, 0x8000_0000);
        model.behave(behaviour);
        if revoke {
            translation.revoke(DEVICE, 1);
        }
        let released = Released::new();
        assert_eq!(translation.flush_due(u64::MAX, &released.release()), None);
        assert_eq!(released.carves(), released_carves, "{behaviour:?}");
        let unconfirmed = recorded(sink, AuditEvent::DmaTranslationUnconfirmed);
        assert_eq!(
            unconfirmed.len(),
            usize::from(released_carves == 0),
            "{behaviour:?}"
        );
    }
}

/// Ends a service body once its scripted parks are spent.
struct Ended;

/// Parks by running the next of its steps.
struct Script<'a>(std::collections::VecDeque<Box<dyn FnMut() + 'a>>);

impl crate::kthread::YieldHandle for Script<'_> {
    fn yield_now(&mut self) {}

    fn park(&mut self) {
        match self.0.pop_front() {
            Some(mut step) => step(),
            None => std::panic::panic_any(Ended),
        }
    }
}

/// The flusher serves only once it has parked, sleeps until the batch's
/// window closes, and confirms the batch then.
#[test]
fn the_flusher_parks_until_a_batch_is_due_and_confirms_it() {
    let (_, task) = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let translation: &'static Translation =
        crate::forever(Box::new(started(model, tree, Vec::new())));
    tree.add(&device_node(DEVICE, STREAM));
    let released: &'static Released = crate::forever(Box::new(Released::new()));
    let release: &'static Release<'static> = crate::forever(Box::new(released.release()));
    let mut bodies = Vec::new();
    translation.serve_frees(u64::MAX, release, |body| {
        bodies.push(body);
        Some(0x77)
    });
    let mut body = bodies.pop().expect("a flusher admitted");
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let mut blocks = chunks(0x8000_0000);
    assert_eq!(
        translation.defer_free(DEVICE, 1, 0, iova, &mut blocks),
        Ok(false),
        "nothing waits before the flusher has parked"
    );
    assert_eq!(translation.unmap(DEVICE, 1, 0, iova), Ok(()));
    let opened = crate::waitq::wait_now_ns().unwrap();
    let syncs = model.syncs();
    let steps: Vec<Box<dyn FnMut()>> = vec![
        Box::new(|| {
            for i in 0..3 {
                deferred_carve(translation, DEVICE, 0x8100_0000 + i * PAGE);
            }
        }),
        Box::new(|| {
            assert_eq!(released.carves(), 0, "the window is still open");
            assert_eq!(
                crate::waitq::DEFERRED_FREE_WAITQ.earliest_deadline(),
                Some(opened + BATCH_WINDOW_NS),
                "parked until it closes"
            );
            crate::test_boot::advance_clock(BATCH_WINDOW_NS);
        }),
        Box::new(|| {
            assert_eq!(released.carves(), 3);
            assert_eq!(model.syncs(), syncs + 1);
            assert_eq!(crate::waitq::DEFERRED_FREE_WAITQ.earliest_deadline(), None);
        }),
    ];
    let mut script = Script(steps.into());
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut script)));
    crate::waitq::DEFERRED_FREE_WAITQ.deregister(task);
    assert!(
        ended.is_err_and(|ended| ended.is::<Ended>()),
        "every step ran"
    );
}

/// Serve frees on a fresh rig, admitting the flusher or not, and answer the
/// translation, its audit and the flusher's body if it was admitted.
fn serving_frees(
    admitted: bool,
) -> (
    &'static Translation,
    &'static TestSink,
    Option<crate::kthread::KernelServiceBody>,
) {
    let (model, tree) = fresh_rig();
    let sink = audit_sink();
    let translation: &'static Translation =
        crate::forever(Box::new(started_with(model, tree, Vec::new(), None, sink)));
    tree.add(&device_node(DEVICE, STREAM));
    let release: &'static Release<'static> = &|_: &[FrameBlock]| {};
    let mut bodies = Vec::new();
    translation.serve_frees(u64::MAX, release, |body| {
        bodies.push(body);
        admitted.then_some(0x77)
    });
    (translation, sink, bodies.pop().filter(|_| admitted))
}

/// Answer whether a free on `translation` was batched, a clock installed so
/// only the batch itself can decline it.
fn batched(translation: &Translation) -> bool {
    let _ = crate::test_boot::claim_scheduler();
    let iova = translation
        .map(DEVICE, 1, 0, &[block(0x8000_0000)], 0, DmaAccess::ReadWrite)
        .unwrap();
    let mut blocks = chunks(0x8000_0000);
    translation
        .defer_free(DEVICE, 1, 0, iova, &mut blocks)
        .unwrap()
}

fn unbatched_cause(sink: &TestSink) -> Option<alloc::string::String> {
    let unbatched = recorded(sink, AuditEvent::DmaFreesUnbatched);
    assert!(unbatched.len() <= 1, "audited once");
    unbatched
        .first()
        .and_then(|event| field(event, "cause").map(alloc::string::String::from))
}

/// A flusher the scheduler refuses is audited, and every free is then
/// confirmed alone.
#[test]
fn a_flusher_the_scheduler_refuses_is_audited_and_defers_nothing() {
    let (translation, sink, _) = serving_frees(false);
    assert_eq!(unbatched_cause(sink).as_deref(), Some("not_admitted"));
    assert!(!batched(translation));
}

/// A flusher that cannot prove its park — here no wait hook is installed for
/// its thread — is audited and ends, and every free is then confirmed alone.
#[test]
fn a_flusher_that_cannot_park_is_audited_and_defers_nothing() {
    let (translation, sink, body) = serving_frees(true);
    let mut body = body.expect("a flusher admitted");
    body(&mut Spins);
    assert_eq!(unbatched_cause(sink).as_deref(), Some("cannot_park"));
    assert!(!batched(translation));
}

/// The units of a malformed table are audited with the family it describes
/// and whether their functions were withheld or published unconfined.
#[test]
fn a_malformed_table_s_units_are_audited_with_what_was_done() {
    for (unconfined, outcome) in [(false, "withheld"), (true, "unconfined")] {
        let sink = audit_sink();
        let units = MalformedUnits {
            family: DmaUnitFamily::AmdVi,
            unconfined,
        };
        units.audit(sink);
        let audited = recorded(sink, AuditEvent::DmaUnitsMalformed);
        assert_eq!(audited.len(), 1);
        assert_eq!(field(&audited[0], "family"), Some("amd-vi"));
        assert_eq!(field(&audited[0], "outcome"), Some(outcome));
    }
}

const GPU_NODE: u32 = 200;
const PM_NODE: u32 = 201;
const HUB: u64 = 0xFEC0_0000;
/// The hub window's length.
const GPU_WINDOW: u64 = 0x4000;
const CORE: Range<u64> = HUB + GPU_WINDOW..HUB + 2 * GPU_WINDOW;

/// The top of the window the GPU's bus carries its DMA through untranslated.
const GPU_BUS: u64 = 0x4_0000_0000;

/// A GPU whose MMU is inside it, as discovery states one: its hub and core
/// windows named, its reset and power domain those of the block at
/// [`PM_NODE`], and the window its bus carries its DMA through, which does
/// not snoop.
fn gpu_master() -> HwNode {
    gpu_master_at(CORE)
}

/// [`gpu_master`] with its core window at `core`.
fn gpu_master_at(core: Range<u64>) -> HwNode {
    let mut gpu = gpu_bare(core);
    gpu.push_resource(HwResource::dma(GPU_BUS, GPU_BUS, DmaCoherence::Unsnooped))
        .unwrap();
    gpu
}

/// [`gpu_master_at`] granted no window.
fn gpu_bare(core: Range<u64>) -> HwNode {
    let mut gpu = gpu_windows(core);
    gpu.push_resource(HwResource::reset(PM_NODE, 0)).unwrap();
    gpu.push_resource(HwResource::power_domain(PM_NODE, 1))
        .unwrap();
    gpu
}

/// The GPU as its `compatible` and its hub and core windows name it.
fn gpu_windows(core: Range<u64>) -> HwNode {
    let mut gpu = HwNode::new(GPU_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Display);
    gpu.push_match_key(HwMatchKey::compatible(tairix_kernel_iommu_v3d::COMPATIBLE).unwrap())
        .unwrap();
    for (window, name) in [
        (
            HUB..HUB + GPU_WINDOW,
            tairix_kernel_iommu_v3d::HUB_PAGE.window,
        ),
        (core, tairix_kernel_iommu_v3d::CORE_PAGE.window),
    ] {
        let resource = HwResource::mmio_named(window.start, window.end - window.start, name);
        gpu.push_resource(resource.unwrap()).unwrap();
    }
    gpu
}

fn pm_block(id: u32) -> Option<HwNode> {
    (id == PM_NODE).then(|| HwNode::new(PM_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Other))
}

/// A port holding the one reset the block at [`PM_NODE`] names first, with
/// the power domain it names second, counting each hold.
struct OneReset {
    holds: core::sync::atomic::AtomicU32,
}

impl DeviceReset for OneReset {
    fn line(
        &self,
        provider: &HwNode,
        reset: u32,
        power: Option<(&HwNode, u32)>,
    ) -> Option<tairix_arch_api::ResetLine> {
        let powered = power.is_none_or(|(domain, index)| domain.id() == PM_NODE && index == 1);
        (provider.id() == PM_NODE && reset == 0 && powered)
            .then_some(tairix_arch_api::ResetLine::new(0))
    }
    fn hold(&self, _line: tairix_arch_api::ResetLine) {
        self.holds.fetch_add(1, Ordering::Relaxed);
    }
    fn release(
        &self,
        _line: tairix_arch_api::ResetLine,
    ) -> Result<(), tairix_arch_api::ResetError> {
        Err(tairix_arch_api::ResetError::NoAnswer)
    }
    fn open(&self, _line: tairix_arch_api::ResetLine) -> Result<(), tairix_arch_api::ResetError> {
        Err(tairix_arch_api::ResetError::NoAnswer)
    }
    fn drain(&self, _line: tairix_arch_api::ResetLine) -> Result<(), tairix_arch_api::ResetError> {
        Err(tairix_arch_api::ResetError::Undrained)
    }
}

static ONE_RESET: OneReset = OneReset {
    holds: core::sync::atomic::AtomicU32::new(0),
};

struct EveryLine;

impl TableCoherence for EveryLine {
    fn write_back(
        &self,
        _phys: u64,
        _len: usize,
    ) -> Result<(), tairix_kernel_iommu_api::IommuError> {
        Ok(())
    }
}

static EVERY_LINE: EveryLine = EveryLine;

static GPU_FRAMES: tairix_kernel_iommu_api::hostmem::HostFrames =
    tairix_kernel_iommu_api::hostmem::HostFrames::new(0x1000_0000);

/// The GPU's unit is its own: only the page of its window the unit fills is
/// kept from every process, the rest being its driver's, and the GPU is the
/// unit's one stream.
#[test]
fn a_master_with_a_unit_inside_keeps_only_the_unit_s_page_back() {
    let gpu = gpu_master();
    assert!(integrated(&gpu));
    assert_eq!(
        register_windows(&gpu).collect::<Vec<_>>(),
        [Range {
            start: HUB + 0x1000,
            end: HUB + 0x2000,
        }]
    );
    assert_eq!(
        integrated_stream(&gpu),
        IommuStreams::new(GPU_NODE, 0, 1).ok()
    );
    let smmu = snooping_unit(tairix_kernel_iommu_smmuv3::COMPATIBLE);
    assert!(!integrated(&smmu));
    assert_eq!(integrated_stream(&smmu), None);
}

/// Taken over unless the kernel holds the reset that would turn the unit off,
/// the GPU's power domain is the same block's, its tables can be written back
/// and its windows hold the unit's pages.
#[test]
fn a_unit_inside_its_master_is_refused_unless_its_reset_is_held() {
    let mapped = MappedRegisters::default();
    let env = |reset, coherence| UnitEnv {
        mmio: &|_, _| panic!("no register is mapped"),
        mapped: &mapped,
        frames: &GPU_FRAMES,
        coherence,
        clock: &NoClock,
        function: None,
        reset,
        node: &pm_block,
    };
    let held: Option<&'static dyn DeviceReset> = Some(&ONE_RESET);
    let written: Option<&'static dyn TableCoherence> = Some(&EVERY_LINE);
    assert_eq!(
        take_over(&gpu_master(), &env(None, written)).err(),
        Some(Refusal::Unheld)
    );
    assert_eq!(
        take_over(&gpu_master(), &env(held, None)).err(),
        Some(Refusal::Unsnooped)
    );
    let with = |extra: HwResource| {
        let mut gpu = gpu_master();
        gpu.push_resource(extra).unwrap();
        gpu
    };
    for (gpu, why) in [
        (with(HwResource::reset(PM_NODE, 2)), "a second reset"),
        (
            with(HwResource::power_domain(PM_NODE + 1, 1)),
            "a second power domain",
        ),
    ] {
        assert_eq!(
            take_over(&gpu, &env(held, written)).err(),
            Some(Refusal::Unheld),
            "{why}"
        );
    }
    let mut elsewhere = gpu_windows(CORE);
    elsewhere
        .push_resource(HwResource::reset(PM_NODE + 7, 0))
        .unwrap();
    elsewhere
        .push_resource(HwResource::dma(GPU_BUS, GPU_BUS, DmaCoherence::Unsnooped))
        .unwrap();
    assert_eq!(
        take_over(&elsewhere, &env(held, written)).err(),
        Some(Refusal::Unheld),
        "a reset another block provides"
    );
    let mut unnamed = HwNode::new(GPU_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Display);
    unnamed
        .push_match_key(HwMatchKey::compatible(tairix_kernel_iommu_v3d::COMPATIBLE).unwrap())
        .unwrap();
    unnamed
        .push_resource(HwResource::mmio(HUB, GPU_WINDOW))
        .unwrap();
    unnamed
        .push_resource(HwResource::dma(GPU_BUS, GPU_BUS, DmaCoherence::Unsnooped))
        .unwrap();
    let mut coreless = HwNode::new(GPU_NODE, HW_NODE_ROOT_ID, HwDeviceClass::Display);
    coreless
        .push_match_key(HwMatchKey::compatible(tairix_kernel_iommu_v3d::COMPATIBLE).unwrap())
        .unwrap();
    coreless
        .push_resource(
            HwResource::mmio_named(HUB, GPU_WINDOW, tairix_kernel_iommu_v3d::HUB_PAGE.window)
                .unwrap(),
        )
        .unwrap();
    coreless
        .push_resource(HwResource::reset(PM_NODE, 0))
        .unwrap();
    coreless
        .push_resource(HwResource::power_domain(PM_NODE, 1))
        .unwrap();
    coreless
        .push_resource(HwResource::dma(GPU_BUS, GPU_BUS, DmaCoherence::Unsnooped))
        .unwrap();
    let short = gpu_master_at(CORE.start..CORE.start + tairix_kernel_iommu_v3d::PAGE_LEN / 2);
    for (gpu, why) in [
        (&unnamed, "no window names the unit's pages"),
        (&coreless, "no window names the core's"),
        (&short, "the core's window ends inside its page"),
    ] {
        assert_eq!(
            take_over(gpu, &env(held, written)).err(),
            Some(Refusal::NoRegisters),
            "{why}"
        );
    }
}

/// What the GPU's unit is taken over with: registers of its own behind each
/// page, which a unit kept reaches for good.
fn gpu_env() -> UnitEnv<'static> {
    #[repr(C, align(4096))]
    struct Registers([u64; 512]);
    let page = || {
        let registers: &'static mut Registers = crate::forever(Box::new(Registers([0; 512])));
        NonNull::from(&mut registers.0).cast::<u8>()
    };
    let pages = [HUB + 0x1000, HUB, CORE.start].map(|base| (base, page()));
    UnitEnv {
        mmio: crate::forever(Box::new(move |base, len| {
            let (_, page) = pages.iter().find(|(at, _)| *at == base)?;
            (len == 0x1000).then_some(*page)
        })),
        mapped: crate::forever(Box::new(MappedRegisters::default())),
        frames: &GPU_FRAMES,
        coherence: Some(&EVERY_LINE),
        clock: &NoClock,
        function: None,
        reset: Some(&ONE_RESET),
        node: &pm_block,
    }
}

#[test]
fn a_unit_inside_its_master_is_taken_over_holding_it() {
    let before = ONE_RESET.holds.load(Ordering::Relaxed);
    let unit = take_over(&gpu_master(), &gpu_env()).expect("the GPU's unit is taken over");
    assert_eq!(unit.family, DmaUnitFamily::V3d);
    assert_eq!(unit.faults, FaultSignal::Requests);
    assert!(unit.unit.integrated().is_some());
    assert_eq!(
        unit.unit.profile().reach.output_limit(),
        1 << 32,
        "what the unit names, past which its bus carries more"
    );
    assert!(
        ONE_RESET.holds.load(Ordering::Relaxed) > before,
        "the GPU is held from take-over"
    );
    let mut bounded = gpu_bare(CORE);
    bounded
        .push_resource(HwResource::dma(
            0x8000_0000,
            0x8000_0000,
            DmaCoherence::Unsnooped,
        ))
        .unwrap();
    let unit = take_over(&bounded, &gpu_env()).expect("the GPU's unit is taken over");
    assert_eq!(
        unit.unit.profile().reach.output_limit(),
        0x8000_0000,
        "what its bus carries, short of what the unit names"
    );
}

/// A GPU whose core window lies over its MMU's page is refused rather than
/// have its unit reach the MMU through two windows.
#[test]
fn a_gpu_whose_core_window_lies_over_its_mmu_s_page_is_refused() {
    let over = gpu_master_at(HUB + 0x1000..HUB + 0x1000 + GPU_WINDOW);
    assert_eq!(
        take_over(&over, &gpu_env()).err(),
        Some(Refusal::NoRegisters)
    );
}

const GENERATION: u64 = 1;

/// A started translation over `model`'s unit, its owner carving one page
/// into its first domain.
fn carved(
    (model, tree): (&'static ModelUnit<'static>, &'static Tree),
) -> (&'static ModelUnit<'static>, Translation, u64) {
    model.enable().unwrap();
    let translation = started(model, tree, Vec::new());
    let first = translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .expect("a carve into the first domain");
    (model, translation, first)
}

/// A context is a domain of its own: its carves reach the device only while
/// it is current, and the first's only while that is.
#[test]
fn a_context_s_carves_reach_the_device_only_while_it_is_current() {
    let (model, translation, first) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .expect("a context");
    let own = translation
        .map(
            DEVICE,
            GENERATION,
            context,
            &[block(0x8000_1000)],
            0,
            DmaAccess::ReadWrite,
        )
        .expect("a carve into the context");
    assert!(own < 16 << 20, "within the context's reach");
    assert_eq!(model.access(STREAM, first, false), Some(0x8000_0000));
    assert_ne!(
        model.access(STREAM, own, false),
        Some(0x8000_1000),
        "not current yet"
    );
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    assert_eq!(model.access(STREAM, own, false), Some(0x8000_1000));
    assert_ne!(model.access(STREAM, first, false), Some(0x8000_0000));
    translation.make_current(DEVICE, GENERATION, 0).unwrap();
    assert_eq!(model.access(STREAM, first, false), Some(0x8000_0000));
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context + 1),
        Err(Errno::NotFound)
    );
}

#[test]
fn a_context_current_or_still_mapping_a_carve_is_not_ended() {
    let (_, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    let carve = translation
        .map(
            DEVICE,
            GENERATION,
            context,
            &[block(0x8000_1000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::Busy),
        "a carve still mapped"
    );
    translation
        .unmap(DEVICE, GENERATION, context, carve)
        .unwrap();
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::Busy),
        "current"
    );
    translation.make_current(DEVICE, GENERATION, 0).unwrap();
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Ok(())
    );
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::NotFound)
    );
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, 0),
        Err(Errno::PermissionDenied),
        "the first ends with its owner"
    );
}

/// A context its unit could not let go of stays, whole, and a later end lets
/// it go.
#[test]
fn a_context_its_unit_could_not_let_go_of_is_ended_again() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    let domains = model.domains();
    model.behave(Behaviour::InsideUnconfirmedDestroy);
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault)
    );
    assert_eq!(model.domains(), domains, "the unit keeps it");
    model.behave(Behaviour::Inside);
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Ok(())
    );
    assert_eq!(model.domains(), domains - 1);
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::NotFound)
    );
}

/// A context with no place to be had among its owner's is refused before
/// its domain is made, so none its unit cannot let go of outlives the
/// refusal uncharged.
#[test]
fn a_context_with_no_place_is_refused_before_its_domain_is_made() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    match &mut *owner_of(&translation).state.lock() {
        OwnerState::Live(contexts) => contexts.next = u32::MAX,
        _ => panic!("a live owner"),
    }
    let domains = model.domains();
    model.behave(Behaviour::InsideUnconfirmedDestroy);
    assert_eq!(
        translation.create_context(DEVICE, GENERATION, 16 << 20),
        Err(Errno::OutOfMemory)
    );
    assert_eq!(model.domains(), domains, "none made");
}

/// A place held for a context the unit could not make is given back, so
/// refusals never grow the room its owner holds.
#[test]
fn a_place_held_for_a_context_not_made_is_given_back() {
    let (model, tree, frames) = rig!(frames Behaviour::Inside);
    let (_, translation, _) = carved((model, tree));
    frames.limit(0);
    assert_eq!(
        translation.create_context(DEVICE, GENERATION, 16 << 20),
        Err(Errno::OutOfMemory)
    );
    match &*owner_of(&translation).state.lock() {
        OwnerState::Live(contexts) => assert_eq!(contexts.reserved, 0),
        _ => panic!("a live owner"),
    }
}

/// Contexts made at once take the places held for them in their ids' order,
/// whichever is made first, and each is found by its id.
#[test]
fn contexts_made_at_once_keep_their_ids_in_order() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    let made = || Domain::new(model, &[], &[], 16 << 20).expect("a domain");
    let (earlier, later) = (made(), made());
    let owner = owner_of(&translation);
    let (first, second) = {
        let mut state = owner.state.lock();
        let OwnerState::Live(contexts) = &mut *state else {
            panic!("a live owner");
        };
        let first = contexts.reserve().expect("a place");
        let second = contexts.reserve().expect("another");
        contexts.add(second, later);
        contexts.add(first, earlier);
        let ids: Vec<u32> = contexts.domains.iter().map(|&(id, _)| id).collect();
        assert_eq!(ids, [0, first, second]);
        assert_eq!(contexts.reserved, 0);
        (first, second)
    };
    for context in [first, second, 0] {
        translation
            .make_current(DEVICE, GENERATION, context)
            .expect("found by its id");
    }
}

#[test]
fn a_unit_not_inside_its_master_offers_no_context_and_no_reset() {
    let (_, translation, _) = carved(rig!(Behaviour::Correct));
    assert_eq!(
        translation.create_context(DEVICE, GENERATION, 16 << 20),
        Err(Errno::NotSupported)
    );
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, 0),
        Err(Errno::NotSupported)
    );
    assert_eq!(
        translation.reset_master(DEVICE, GENERATION),
        Err(Errno::NotSupported)
    );
    assert_eq!(
        translation.context_bytes(DEVICE, 16 << 20),
        Err(Errno::NotSupported)
    );
}

/// A reset brings the device back with no context current, and the owner's
/// end holds the device before its domains go.
#[test]
fn a_reset_leaves_no_context_current_and_the_owner_s_end_holds_the_device() {
    let (model, translation, first) = carved(rig!(Behaviour::Inside));
    assert_eq!(
        translation.context_bytes(DEVICE, 16 << 20),
        Ok(16 * 1024 + PAGE),
        "what a context charges is its unit's account"
    );
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(model.master_cycles().0, 1);
    assert_eq!(model.access(STREAM, first, false), None, "none current");
    translation.make_current(DEVICE, GENERATION, 0).unwrap();
    assert_eq!(model.access(STREAM, first, false), Some(0x8000_0000));
    let before = model.master_cycles().1;
    assert!(translation.revoke(DEVICE, GENERATION));
    assert!(model.master_cycles().1 > before, "held as its owner ends");
}

#[test]
fn a_context_is_made_current_from_another_in_one_switch() {
    let (model, translation, first) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    let before = model.switches();
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    assert_eq!(model.switches(), before + 1, "no block between the two");
    assert_eq!(
        model.attached(STREAM).map(|domain| domain.0 != 0),
        Some(true)
    );
    translation.make_current(DEVICE, GENERATION, 0).unwrap();
    assert_eq!(model.switches(), before + 2);
    assert_eq!(model.access(STREAM, first, false), Some(0x8000_0000));
}

/// A switch whose master's traffic never stopped may leave either domain
/// walked: the context it was bound for is not ended until a reset settles
/// the device, which leaves neither counting the stream.
#[test]
fn a_context_a_switch_may_have_left_walked_ends_only_after_a_reset() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    model.behave(Behaviour::InsideStalled);
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault)
    );
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Err(Errno::Busy),
        "it may still be walked"
    );
    model.behave(Behaviour::Inside);
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, context),
        Ok(())
    );
}

#[test]
fn a_node_behind_a_unit_inside_it_is_on_a_path_that_says_so() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    assert_eq!(
        translation.dma_path(DEVICE),
        DmaPath::Translated {
            output_limit: model.profile().reach.output_limit(),
            inside: true,
        }
    );
}

/// A device with a unit inside it whose node could not hold the stream
/// naming that unit masters nothing, its unit taken over or not; naming the
/// stream, it is translated through the unit.
#[test]
fn a_device_naming_no_stream_of_the_unit_inside_it_is_stranded() {
    let (model, tree) = rig!(Behaviour::Inside);
    tree.add(&gpu_master());
    let inside = Unit {
        node: GPU_NODE,
        faults: FaultSignal::Requests,
        family: DmaUnitFamily::V3d,
        ..unit(model, Vec::new())
    };
    let (translation, _) = Translation::started(vec![inside], Vec::new(), tree, audit_sink(), None);
    let stranded = DmaPath::Stranded {
        unit: Some(GPU_NODE),
    };
    assert_eq!(translation.dma_path(GPU_NODE), stranded, "its unit taken");
    let (other, untaken) = rig!(Behaviour::Correct);
    untaken.add(&gpu_master());
    let (elsewhere, _) = Translation::started(
        vec![unit(other, Vec::new())],
        vec![REGISTERS],
        untaken,
        audit_sink(),
        None,
    );
    assert_eq!(elsewhere.dma_path(GPU_NODE), stranded, "its unit not taken");
    let mut named = gpu_master();
    let stream = integrated_stream(&named).expect("a unit inside it");
    named
        .push_resource(HwResource::iommu_stream(stream))
        .unwrap();
    tree.drop_node(GPU_NODE);
    tree.add(&named);
    assert_eq!(
        translation.dma_path(GPU_NODE),
        DmaPath::Translated {
            output_limit: model.profile().reach.output_limit(),
            inside: true,
        }
    );
}

/// A started translation over `watching`, its unit keeping `reserved`,
/// translating [`DEVICE`].
fn watched(
    watching: &'static Watching,
    tree: &'static Tree,
    reserved: Vec<IommuReservedWindow>,
) -> Translation {
    tree.add(&device_node(DEVICE, STREAM));
    let (translation, outcomes) = Translation::started(
        vec![Unit {
            unit: watching,
            ..unit(watching.model, reserved)
        }],
        vec![REGISTERS],
        tree,
        audit_sink(),
        None,
    );
    assert!(matches!(
        outcomes[..],
        [(UNIT_NODE, UnitOutcome::Translating(..))]
    ));
    translation
}

/// `translation`, its units' faults served and audited to `sink`.
fn served(translation: Translation, sink: &'static TestSink) -> &'static Translation {
    let translation: &'static Translation = crate::forever(Box::new(translation));
    let env = FaultEnv {
        table: crate::forever(Box::new(IrqTable::new(31))),
        controller: &OK_CONTROLLER,
        msi: None,
        audit: sink,
        clock: &NoClock,
    };
    translation.serve_faults(&env, |_body| None);
    translation
}

/// A started translation over `model`'s unit, drained at its owner's
/// requests as a unit inside its master is, translating [`DEVICE`], its
/// faults served and audited to `sink`.
fn requested(
    model: &'static ModelUnit<'static>,
    tree: &'static Tree,
    sink: &'static TestSink,
) -> &'static Translation {
    tree.add(&device_node(DEVICE, STREAM));
    let inside = Unit {
        faults: FaultSignal::Requests,
        family: DmaUnitFamily::V3d,
        ..unit(model, Vec::new())
    };
    let (translation, _) = Translation::started(vec![inside], vec![REGISTERS], tree, sink, None);
    served(translation, sink)
}

/// A GPU that keeps faulting storms its stream through the drains its
/// driver's requests make; containing the storm silences the stream through
/// the unit, which is handing its records over as it does.
#[test]
fn a_storm_drained_at_its_owner_s_requests_is_silenced_through_the_unit() {
    let model: &'static tairix_kernel_iommu_v3d::model::Model<'static> = crate::forever(Box::new(
        tairix_kernel_iommu_v3d::model::Model::new(&GPU_FRAMES),
    ));
    let gpu = tairix_kernel_iommu_v3d::V3dUnit::new(
        model.pages(),
        model.frames(),
        model,
        &NoClock,
        model,
        tairix_arch_api::ResetLine::new(0),
        UNBOUNDED_BUS,
    )
    .expect("the GPU's unit is taken over");
    let unit = kept(gpu).expect("kept");
    unit.integrated()
        .expect("inside its master")
        .reset_master()
        .expect("the GPU comes up");
    let sink = audit_sink();
    let tree: &'static Tree = crate::forever(Box::new(Tree::new()));
    let (translation, _) = Translation::started(
        vec![Unit {
            node: GPU_NODE,
            unit,
            reserved: Vec::new(),
            faults: FaultSignal::Requests,
            family: DmaUnitFamily::V3d,
            counts: FaultCounts::default(),
            requested: RequestedFaults::default(),
        }],
        Vec::new(),
        tree,
        sink,
        None,
    );
    let translation = served(translation, sink);
    for _ in 0..FAULT_LIMITS.storm {
        let _ = model.access(tairix_kernel_iommu_v3d::STREAM, PAGE, false);
        translation.drain_requested(0);
    }
    let storms = recorded(sink, AuditEvent::DmaTranslationStorm);
    assert_eq!(storms.len(), 1);
    assert_eq!(field(&storms[0], "outcome"), Some("silenced"));
    assert_eq!(units(translation)[0].streams_silenced, 1);
}

/// A unit drained at its owner's requests has what it holds recorded as a
/// removal of the owner's is confirmed and as the owner ends, laid at the
/// owner's device's door, before any later request.
#[test]
fn faults_drained_at_requests_are_recorded_at_each_removal_and_at_the_owner_s_end() {
    let (model, tree) = rig!(Behaviour::Correct);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    let iova = translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    assert_eq!(translation.unmap(DEVICE, GENERATION, 0, iova), Ok(()));
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(
        faults.len(),
        1,
        "recorded as the carve's removal was confirmed"
    );
    assert_eq!(field(&faults[0], "node"), Some("7"));
    assert_eq!(model.access(STREAM, 2 * PAGE, true), None);
    assert!(translation.revoke(DEVICE, GENERATION));
    let faults = recorded(sink, AuditEvent::DmaTranslationFault);
    assert_eq!(faults.len(), 2, "and as its owner ended");
    assert_eq!(field(&faults[1], "node"), Some("7"));
}

/// A unit drained at its owner's requests records what it holds at each
/// switch and each reset its owner asks for.
#[test]
fn faults_drained_at_requests_are_recorded_at_each_switch_and_reset() {
    let (model, tree) = rig!(Behaviour::Inside);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    assert_eq!(model.access(STREAM, PAGE, true), None);
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    let faults = || recorded(sink, AuditEvent::DmaTranslationFault).len();
    assert_eq!(faults(), 1, "recorded at the switch");
    assert_eq!(model.access(STREAM, PAGE, true), None);
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(faults(), 2, "and at the reset");
}

/// A context made current answers its owner's select only while the unit
/// still translates the stream through it: one the kernel silenced since, or
/// whose traffic stopped, is refused until a reset, as every other select is.
#[test]
fn a_current_context_whose_stream_was_silenced_is_refused_until_a_reset() {
    let (model, tree) = rig!(Behaviour::Inside);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    model.silence(STREAM).unwrap();
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault),
        "the stream is translated through no context"
    );
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, 0),
        Err(Errno::DeviceFault),
        "nor may another take it"
    );
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Ok(())
    );
    assert!(!model.silenced(STREAM));
}

/// A storm the switch's own drain finds silences the stream it just made
/// current, so the switch is refused, and every switch after it until a
/// reset, rather than answered on a stream no context translates.
#[test]
fn a_switch_whose_drain_storms_its_stream_is_refused() {
    let (model, tree) = rig!(Behaviour::Inside);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    for _ in 0..FAULT_LIMITS.storm {
        assert_eq!(model.access(STREAM, PAGE, true), None);
    }
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault)
    );
    assert!(model.silenced(STREAM));
    assert_eq!(recorded(sink, AuditEvent::DmaTranslationStorm).len(), 1);
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault),
        "until a reset"
    );
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Ok(())
    );
}

/// A stream silenced once the switch moved it — by a storm another call's
/// drain found — is found by the switch's own confirmation though its drain
/// found nothing, so the switch is refused rather than answered on a stream
/// no context translates.
#[test]
fn a_switch_whose_stream_another_drain_silenced_is_refused() {
    let (model, tree) = rig!(Behaviour::InsideSilencedAsMoved);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation
        .map(
            DEVICE,
            GENERATION,
            0,
            &[block(0x8000_0000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault)
    );
    assert!(model.silenced(STREAM));
    assert!(
        recorded(sink, AuditEvent::DmaTranslationFault).is_empty(),
        "its own drain found nothing"
    );
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault),
        "until a reset"
    );
    translation.reset_master(DEVICE, GENERATION).unwrap();
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Ok(())
    );
}

/// An adoption the heap fails once its unit attached the owner's streams
/// leaves every stream its firmware windows: the room its contexts needed was
/// had before any firmware domain was given up.
#[test]
fn an_adoption_starved_after_its_attach_leaves_every_stream_its_firmware_windows() {
    let (model, tree) = rig!(Behaviour::Correct);
    let watching = Watching::over(model);
    let translation = watched(watching, tree, vec![firmware_window(STREAM)]);
    watching.starve.store(true, Ordering::Relaxed);
    let starved = translation.map(
        DEVICE,
        GENERATION,
        0,
        &[block(0x8000_0000)],
        0,
        DmaAccess::ReadWrite,
    );
    crate::test_alloc::refuse_allocations_on_current_thread(false);
    assert_eq!(starved, Err(DmaError::Alloc(AllocError::OutOfMemory)));
    assert_eq!(
        model.access(STREAM, 0x7B80_0040, false),
        Some(0x7B80_0040),
        "the firmware window is still reachable"
    );
}

/// A unit inside its master confirms a removal only once the master falls
/// idle, stopping one still busy, which only its owner can time, so no free
/// of that owner's waits in the batch: one from its first context or another
/// is declined, still mapped, and confirmed in the owner's own unmap.
#[test]
fn a_unit_inside_its_master_has_each_free_confirmed_in_its_owner_s_call() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, translation, first) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    let made = translation
        .map(
            DEVICE,
            GENERATION,
            context,
            &[block(0x8000_1000)],
            0,
            DmaAccess::ReadWrite,
        )
        .unwrap();
    translation.open_batch(u64::MAX);
    for (context, iova, phys) in [
        (FIRST_CONTEXT, first, 0x8000_0000),
        (context, made, 0x8000_1000),
    ] {
        let mut blocks = chunks(phys);
        assert_eq!(
            translation.defer_free(DEVICE, GENERATION, context, iova, &mut blocks),
            Ok(false)
        );
        assert_eq!(blocks.len(), 1, "a declined carve keeps its blocks");
        if context == FIRST_CONTEXT {
            assert!(
                model.access(STREAM, iova, true).is_some(),
                "and its mapping"
            );
        }
        let syncs = model.syncs();
        assert_eq!(translation.unmap(DEVICE, GENERATION, context, iova), Ok(()));
        assert_eq!(model.syncs(), syncs + 1, "confirmed in the owner's call");
    }
    let released = Released::new();
    assert_eq!(translation.flush_due(u64::MAX, &released.release()), None);
    assert_eq!(released.carves(), 0, "nothing waited in the batch");
}

/// A switch is confirmed only while it stands: one another call's switch, or
/// a reset, overtook before it was confirmed is answered busy.
#[test]
fn a_switch_another_call_overtook_is_not_confirmed() {
    let (_, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    translation
        .make_current(DEVICE, GENERATION, context)
        .unwrap();
    let owner = owner_of(&translation);
    let mut state = owner.state.lock();
    let OwnerState::Live(contexts) = &mut *state else {
        panic!("a live owner");
    };
    assert_eq!(contexts.confirm_current(context, &owner.streams), Ok(()));
    assert_eq!(
        contexts.confirm_current(0, &owner.streams),
        Err(Errno::Busy),
        "another's switch stands"
    );
    contexts.release(&owner.streams).unwrap();
    assert_eq!(
        contexts.confirm_current(context, &owner.streams),
        Err(Errno::Busy),
        "a reset left none current"
    );
}

/// [`DEVICE`]'s owner.
fn owner_of(translation: &Translation) -> Arc<Owner> {
    translation
        .owners
        .lock()
        .nodes
        .get(&DEVICE)
        .cloned()
        .expect("an owner")
}

/// The unit's handle for the first domain of `node`'s owner.
fn first_domain(translation: &Translation, node: u32) -> DomainId {
    let owner = translation
        .owners
        .lock()
        .nodes
        .get(&node)
        .cloned()
        .expect("an owner");
    let state = owner.state.lock();
    let OwnerState::Live(contexts) = &*state else {
        panic!("a live owner");
    };
    contexts
        .domains
        .iter()
        .find(|(id, _)| *id == FIRST_CONTEXT)
        .map(|(_, domain)| domain.id())
        .expect("the first domain")
}

/// An owner whose unit could not confirm what was freed from it keeps its own
/// freed carves alone; another owner's, confirmed, are released.
#[test]
fn an_owner_s_unconfirmed_frees_keep_no_other_owner_s_carves() {
    let _ = crate::test_boot::claim_scheduler();
    let (model, tree) = rig!(Behaviour::Correct);
    let watching = Watching::over(model);
    let translation = watched(watching, tree, Vec::new());
    tree.add(&device_node(DEVICE + 1, STREAM + 1));
    translation.open_batch(u64::MAX);
    deferred_carve(&translation, DEVICE, 0x8000_1000);
    deferred_carve(&translation, DEVICE + 1, 0x8000_2000);
    *watching.unconfirmed.lock() = Some(first_domain(&translation, DEVICE + 1));
    let released = Released::new();
    assert_eq!(translation.flush_due(u64::MAX, &released.release()), None);
    assert_eq!(
        *released.0.lock().unwrap(),
        [vec![block(0x8000_1000)]],
        "the first owner's alone"
    );
}

/// A switch the unit could not make leaves the device stopped: even the
/// context still counted current is refused until a reset brings it back.
#[test]
fn a_failed_switch_refuses_every_switch_until_a_reset() {
    let (model, translation, first) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    model.behave(Behaviour::InsideStalled);
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Err(Errno::DeviceFault)
    );
    model.behave(Behaviour::Inside);
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, 0),
        Err(Errno::DeviceFault),
        "the first, still counted current"
    );
    translation.reset_master(DEVICE, GENERATION).unwrap();
    translation.make_current(DEVICE, GENERATION, 0).unwrap();
    assert_eq!(model.access(STREAM, first, false), Some(0x8000_0000));
}

/// A switch the heap could not record touches no device and stops nothing.
#[test]
fn a_switch_refused_for_want_of_memory_leaves_the_device_running() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, 16 << 20)
        .unwrap();
    let switches = model.switches();
    crate::test_alloc::refuse_allocations_on_current_thread(true);
    let refused = translation.make_current(DEVICE, GENERATION, context);
    crate::test_alloc::refuse_allocations_on_current_thread(false);
    assert_eq!(refused, Err(Errno::OutOfMemory));
    assert_eq!(model.switches(), switches, "the unit was never asked");
    assert_eq!(
        translation.make_current(DEVICE, GENERATION, context),
        Ok(())
    );
}

/// Ending the first context is refused before its owner is reached, so the
/// refused request makes no domain.
#[test]
fn ending_the_first_context_reaches_no_owner() {
    let (model, tree) = rig!(Behaviour::Inside);
    let translation = started(model, tree, Vec::new());
    assert_eq!(
        translation.destroy_context(DEVICE, GENERATION, 0),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(model.domains(), 0, "no first domain was made");
    assert!(
        translation.node_records(0, 8).unwrap().is_empty(),
        "nor any owner"
    );
}

/// An owner that has ended is never reset: its end left the device held.
#[test]
fn an_ended_owner_s_device_is_not_reset() {
    let (model, translation, _) = carved(rig!(Behaviour::Inside));
    assert!(translation.revoke(DEVICE, GENERATION));
    let (resets, _) = model.master_cycles();
    assert_eq!(
        translation.reset_master(DEVICE, GENERATION),
        Err(Errno::DeviceOffline)
    );
    assert_eq!(model.master_cycles().0, resets, "left as its end held it");
}

/// A unit drained at its owner's requests whose records never run out is
/// drained a window's worth at most, each pass charged, so the request ends;
/// with the window's drains spent the next leaves the records with the unit.
#[test]
fn a_requested_drain_whose_records_never_run_out_ends() {
    let (model, tree) = rig!(Behaviour::EndlessFaults);
    let sink = audit_sink();
    let translation = requested(model, tree, sink);
    translation.drain_requested(0);
    assert_eq!(model.access(0x0018, PAGE, false), None);
    translation.drain_requested(0);
    assert!(
        recorded(sink, AuditEvent::DmaTranslationFault).is_empty(),
        "the window's drains are spent"
    );
}

/// A unit drained at its owner's requests is heard whatever the heap: the
/// budget a task of its own would drain under is never made for it.
#[test]
fn a_unit_drained_at_requests_is_heard_with_no_room_for_a_task_s_budget() {
    let (model, tree) = rig!(Behaviour::Inside);
    tree.add(&device_node(DEVICE, STREAM));
    let inside = Unit {
        faults: FaultSignal::Requests,
        family: DmaUnitFamily::V3d,
        ..unit(model, Vec::new())
    };
    let (translation, _) =
        Translation::started(vec![inside], vec![REGISTERS], tree, audit_sink(), None);
    let translation: &'static Translation = crate::forever(Box::new(translation));
    let env = FaultEnv {
        table: crate::forever(Box::new(IrqTable::new(31))),
        controller: &OK_CONTROLLER,
        msi: None,
        audit: audit_sink(),
        clock: &NoClock,
    };
    // A budget's stream table is the one large allocation serving makes.
    crate::test_alloc::refuse_allocations_from_on_current_thread(4096);
    translation.serve_faults(&env, |_body| None);
    crate::test_alloc::refuse_allocations_from_on_current_thread(usize::MAX);
    assert_eq!(units(translation)[0].faults, DmaFaultSignal::Requests);
}

/// A context reaches all its unit's shape for its aperture holds, not just
/// the aperture: its first carve lands at the top of the shape's reach.
#[test]
fn a_context_reaches_all_its_unit_s_shape_holds() {
    let (_, translation, _) = carved(rig!(Behaviour::Inside));
    let context = translation
        .create_context(DEVICE, GENERATION, (16 << 20) + PAGE)
        .expect("a context");
    let top = translation
        .map(
            DEVICE,
            GENERATION,
            context,
            &[block(0x8000_1000)],
            0,
            DmaAccess::ReadWrite,
        )
        .expect("a carve into the context");
    assert_eq!(top, (17 << 20) - PAGE, "the model's shape fills its MiB");
}

/// What a context is charged is its unit's account of the aperture its
/// domain is made with: the reach in whole pages.
#[test]
fn a_context_is_charged_for_its_reach_in_whole_pages() {
    let (_, translation, _) = carved(rig!(Behaviour::Inside));
    assert_eq!(
        translation.context_bytes(DEVICE, (31 << 20) + 1),
        Ok(31 * 1024 + PAGE)
    );
}
