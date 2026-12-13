use super::*;
use std::sync::Mutex;
use std::vec::Vec;
use tairix_abi::{HwDeviceClass, HwResource};
use tairix_arch_api::devreset::conformance::{self, ResetProbe};
use tairix_fdt::write::FdtWriter;

const PM_BASE: u64 = 0xfe10_0000;
/// Bits of `PM_GRAFX` that are the firmware's: no operation may change them.
const FIRMWARE_GRAFX: u32 = 0b10_0111;

#[derive(Copy, Clone, Default)]
struct Bridge {
    stop: bool,
    ack: bool,
}

struct State {
    grafx: u32,
    /// The register bridge, then the memory bridge.
    bridges: [Bridge; 2],
    clocked: bool,
    stalled: bool,
    /// The memory bridge keeps acknowledging a stop once released from it.
    jammed: bool,
    outstanding: u32,
    now: u64,
}

/// The block's V3D reset and its two bridges, each bridge acknowledging only
/// while the V3D is out of reset with its clock running, the memory bridge's
/// stop only once its traffic has drained.
struct Model(Mutex<State>);

impl Model {
    fn new() -> Self {
        Self(Mutex::new(State {
            grafx: FIRMWARE_GRAFX,
            bridges: [Bridge::default(); 2],
            clocked: true,
            stalled: false,
            jammed: false,
            outstanding: 0,
            now: 0,
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().expect("model lock")
    }

    fn settle(state: &mut State) {
        if !state.clocked || state.grafx & PM_V3DRSTN == 0 {
            return;
        }
        let [registers, memory] = &mut state.bridges;
        registers.ack = registers.stop;
        if memory.stop && !state.stalled {
            state.outstanding = 0;
        }
        memory.ack = (memory.stop && state.outstanding == 0) || (state.jammed && memory.ack);
    }

    fn bridge_at(offset: usize) -> usize {
        match offset {
            ASB_V3D_REGISTERS => 0,
            ASB_V3D_MEMORY => 1,
            other => panic!("no bridge at {other:#x}"),
        }
    }

    fn open(bridge: Bridge) -> bool {
        !bridge.stop && !bridge.ack
    }
}

fn carries_password(value: u32) -> u32 {
    assert_eq!(
        value & PASSWORD_MASK,
        PM_PASSWORD,
        "every write carries the password"
    );
    value & !PASSWORD_MASK
}

impl PmMmio for &Model {
    fn pm_read(&self, offset: usize) -> u32 {
        assert_eq!(offset, PM_GRAFX);
        self.state().grafx
    }
    fn pm_write(&self, offset: usize, value: u32) {
        assert_eq!(offset, PM_GRAFX);
        let mut state = self.state();
        state.grafx = carries_password(value);
        Model::settle(&mut state);
    }
    fn bridge_read(&self, offset: usize) -> u32 {
        let mut state = self.state();
        Model::settle(&mut state);
        let bridge = state.bridges[Model::bridge_at(offset)];
        (u32::from(bridge.stop) * ASB_REQ_STOP) | (u32::from(bridge.ack) * ASB_ACK)
    }
    fn bridge_write(&self, offset: usize, value: u32) {
        let mut state = self.state();
        let at = Model::bridge_at(offset);
        state.bridges[at].stop = carries_password(value) & ASB_REQ_STOP != 0;
        Model::settle(&mut state);
    }
    fn now_ns(&self) -> u64 {
        let mut state = self.state();
        state.now += 100;
        state.now
    }
}

impl ResetProbe for Model {
    fn in_reset(&self) -> bool {
        self.state().grafx & PM_V3DRSTN == 0
    }
    fn registers_reachable(&self) -> bool {
        let state = self.state();
        state.grafx & PM_V3DRSTN != 0 && Model::open(state.bridges[0])
    }
    fn reaches_memory(&self) -> bool {
        let state = self.state();
        state.grafx & PM_V3DRSTN != 0 && Model::open(state.bridges[1])
    }
    fn outstanding(&self) -> u32 {
        self.state().outstanding
    }
    fn begin_access(&self) {
        self.state().outstanding += 1;
    }
    fn clock(&self, running: bool) {
        self.state().clocked = running;
    }
    fn stall(&self, stalled: bool) {
        self.state().stalled = stalled;
    }
    fn jam(&self, jammed: bool) {
        self.state().jammed = jammed;
    }
}

fn node_at(id: u32, base: u64) -> HwNode {
    let mut node = HwNode::new(id, 0, HwDeviceClass::Other);
    node.push_resource(HwResource::mmio(base, 0x114))
        .expect("room for a window");
    node
}

#[test]
fn the_v3d_reset_meets_the_device_reset_contract() {
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, PM_BASE);
    let block = node_at(1, PM_BASE);
    let line = pm
        .line(&block, V3D_RESET, Some((&block, V3D_POWER_DOMAIN)))
        .expect("the V3D's line");
    conformance::run(&pm, line, &model);
    assert_eq!(
        model.state().grafx & !PM_V3DRSTN,
        FIRMWARE_GRAFX,
        "only the V3D's reset bit is ever changed"
    );
}

#[test]
fn only_the_block_s_v3d_reset_with_its_own_power_domain_names_a_line() {
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, PM_BASE);
    let block = node_at(1, PM_BASE);
    let other = node_at(2, PM_BASE + 0x1000);
    conformance::run_lines(&pm, &block, V3D_RESET, V3D_POWER_DOMAIN, &other);
}

#[test]
fn a_held_v3d_s_bridges_are_stopped_before_its_reset_is_asserted() {
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, PM_BASE);
    assert_eq!(pm.release(V3D_LINE), Ok(()));
    assert_eq!(pm.open(V3D_LINE), Ok(()));
    model.begin_access();
    pm.hold(V3D_LINE);
    let state = model.state();
    assert!(state.bridges.iter().all(|bridge| bridge.stop && bridge.ack));
    assert_eq!(state.outstanding, 0, "the hold drained what the V3D began");
}

#[test]
fn a_line_the_block_did_not_name_is_refused() {
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, PM_BASE);
    let stray = ResetLine::new(1);
    assert_eq!(pm.release(stray), Err(ResetError::NoAnswer));
    assert_eq!(pm.open(stray), Err(ResetError::NoAnswer));
    assert_eq!(pm.drain(stray), Err(ResetError::Undrained));
    pm.hold(stray);
    assert_eq!(model.state().grafx, FIRMWARE_GRAFX, "nothing was touched");
}

fn be_cells(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Where the pinned Pi 4 tree places the block's three windows on `/soc`.
const PINNED_BASES: [u32; 3] = [0x7e10_0000, 0x7e00_a000, 0x7ec1_1000];
/// How long it states them.
const PINNED_LENGTHS: [u32; 3] = [0x114, 0x24, 0x20];

/// The power-management block under `/soc` as the pinned Pi 4 tree describes
/// it, its windows at `bases` and `lengths` long.
fn pm_tree(bases: [u32; 3], lengths: [u32; 3]) -> Vec<u8> {
    let mut b = FdtWriter::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 2);
    b.prop_u32("#size-cells", 1);
    b.begin_node("soc");
    b.prop_str("compatible", "simple-bus");
    b.prop_u32("#address-cells", 1);
    b.prop_u32("#size-cells", 1);
    b.prop(
        "ranges",
        &be_cells(&[
            0x7e00_0000,
            0,
            0xfe00_0000,
            0x0180_0000,
            0x7c00_0000,
            0,
            0xfc00_0000,
            0x0200_0000,
        ]),
    );
    b.begin_node("watchdog@7e100000");
    b.prop_strs("compatible", &["brcm,bcm2711-pm", "brcm,bcm2835-pm-wdt"]);
    b.prop(
        "reg",
        &be_cells(&[
            bases[0], lengths[0], bases[1], lengths[1], bases[2], lengths[2],
        ]),
    );
    b.prop_strs("reg-names", &["pm", "asb", "rpivid_asb"]);
    b.prop_u32("#power-domain-cells", 1);
    b.prop_u32("#reset-cells", 1);
    b.end_node();
    b.end_node();
    b.end_node();
    b.build()
}

#[test]
fn the_block_s_windows_are_found_by_name_through_the_bus_ranges() {
    let blob = pm_tree(PINNED_BASES, PINNED_LENGTHS);
    let fdt = Fdt::new(&blob).expect("valid fdt");
    assert_eq!(
        pm_windows(&fdt),
        Some(PmWindows {
            pm: 0xfe10_0000,
            bridges: 0xfec1_1000,
        })
    );
}

#[test]
fn a_tree_without_the_block_or_with_its_windows_short_has_none() {
    let blob = pm_tree(PINNED_BASES, [0x10c, 0x24, 0x20]);
    let fdt = Fdt::new(&blob).expect("valid fdt");
    assert_eq!(pm_windows(&fdt), None, "a power window short of PM_GRAFX");
    let blob = pm_tree(PINNED_BASES, [0x114, 0x24, 0x0c]);
    let fdt = Fdt::new(&blob).expect("valid fdt");
    assert_eq!(
        pm_windows(&fdt),
        None,
        "a bridge window short of the memory bridge"
    );
    let mut b = FdtWriter::new();
    b.begin_node("");
    b.end_node();
    let blob = b.build();
    let fdt = Fdt::new(&blob).expect("valid fdt");
    assert_eq!(pm_windows(&fdt), None);
}

#[test]
fn a_window_whose_registers_are_off_a_word_is_refused() {
    for (bases, window) in [
        ([0x7e10_0002, 0x7e00_a000, 0x7ec1_1000], "the power window"),
        ([0x7e10_0000, 0x7e00_a000, 0x7ec1_1001], "the bridge window"),
    ] {
        let blob = pm_tree(bases, PINNED_LENGTHS);
        let fdt = Fdt::new(&blob).expect("valid fdt");
        assert_eq!(pm_windows(&fdt), None, "{window} off a word boundary");
    }
}

#[derive(Default)]
struct Nodes(Vec<HwNode>);

impl tairix_arch_api::platform::HwNodeSink for Nodes {
    fn emit(&mut self, node: HwNode) -> Result<(), tairix_arch_api::platform::DiscoveryError> {
        self.0.push(node);
        Ok(())
    }
}

#[test]
fn the_block_is_the_kernel_s_so_no_driver_is_given_it() {
    use tairix_arch_api::platform::PlatformDiscovery;
    let blob = pm_tree(PINNED_BASES, PINNED_LENGTHS);
    let fdt = Fdt::new(&blob).expect("valid fdt");
    let mut nodes = Nodes::default();
    crate::platform::FdtDiscovery::new(fdt)
        .discover(&mut nodes)
        .expect("discovery succeeds");
    let block = nodes
        .0
        .iter()
        .find(|node| {
            node.match_keys()
                .iter()
                .any(|key| key.compatible_bytes() == PM_COMPATIBLE)
        })
        .expect("the block is emitted");
    assert!(block.is_kernel_driven());
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, PM_BASE);
    assert!(
        pm.line(block, V3D_RESET, Some((block, V3D_POWER_DOMAIN)))
            .is_some(),
        "the block discovery emits names the V3D's line"
    );
}

/// The pinned Pi 4 tree where one is staged, the node the block's V3D reset
/// resets enabled as the image's overlay enables it: the firmware's own tree
/// leaves the V3D disabled, so the walk would not reach it.
pub(crate) fn pinned_tree_with_its_v3d_enabled() -> Option<Vec<u8>> {
    let workspace = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let mut blob = tairix_fuzzseed::firmware::pi4_dtb(workspace)?;
    let status = {
        let fdt = Fdt::new(&blob).expect("the pinned tree parses");
        let block = fdt
            .find_compatible(PM_COMPATIBLE)
            .and_then(|node| node.phandle())
            .expect("the block has a phandle");
        let resets = be_cells(&[block, V3D_RESET]);
        let v3d = fdt
            .nodes()
            .filter_map(Result::ok)
            .find(|node| {
                node.property("resets")
                    .is_some_and(|named| named.value() == resets.as_slice())
            })
            .expect("a node is reset by the block's V3D reset");
        let status = v3d.property("status").expect("a status").value();
        assert_eq!(status, b"disabled\0", "the V3D is left disabled");
        status.as_ptr().addr() - blob.as_ptr().addr()
    };
    // As long as the value it replaces, so nothing after it moves; a status
    // reads by its first string.
    let enabled = b"okay\0\0\0\0\0";
    blob[status..status + enabled.len()].copy_from_slice(enabled);
    Some(blob)
}

/// Over the pinned Pi 4 tree: the block's windows found by name, the V3D's
/// one reset and one power domain naming the block the walk emits, and the
/// line they name the V3D's.
#[test]
fn the_pinned_tree_s_v3d_names_the_line_the_block_holds() {
    use tairix_arch_api::platform::PlatformDiscovery;
    let Some(blob) = pinned_tree_with_its_v3d_enabled() else {
        std::eprintln!("SKIP: no pinned Pi 4 firmware tree is staged");
        return;
    };
    let fdt = Fdt::new(&blob).expect("the pinned tree parses");
    let windows = pm_windows(&fdt).expect("the block's windows");
    assert_eq!(
        windows,
        PmWindows {
            pm: 0xfe10_0000,
            bridges: 0xfec1_1000,
        }
    );
    let mut nodes = Nodes::default();
    crate::platform::FdtDiscovery::new(fdt)
        .discover(&mut nodes)
        .expect("the pinned tree walks");
    let block = nodes
        .0
        .iter()
        .find(|node| {
            node.match_keys()
                .iter()
                .any(|key| key.compatible_bytes() == PM_COMPATIBLE)
        })
        .expect("the block is emitted");
    let v3d = nodes
        .0
        .iter()
        .find(|node| node.resets().any(|reset| reset == (block.id(), V3D_RESET)))
        .expect("the V3D is emitted with the block's reset");
    assert_eq!(
        v3d.resets().collect::<Vec<_>>(),
        [(block.id(), V3D_RESET)],
        "one reset, the block's"
    );
    assert_eq!(
        v3d.power_domains().collect::<Vec<_>>(),
        [(block.id(), V3D_POWER_DOMAIN)],
        "one power domain, the block's"
    );
    let model = Model::new();
    let pm = Bcm2711Pm::new(&model, windows.pm);
    assert_eq!(
        pm.line(block, V3D_RESET, Some((block, V3D_POWER_DOMAIN))),
        Some(V3D_LINE)
    );
}
