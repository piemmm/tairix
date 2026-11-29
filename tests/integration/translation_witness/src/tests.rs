extern crate std;

use std::vec::Vec;

use tairix_abi::blkio::FaultDomainState;
use tairix_abi::{Errno, HwDeviceClass, HwResource, HwTreeHeader, HW_NODE_ROOT_ID};
use tairix_kernel_core::{HwNodeLiveness, NodeEndpoints};
use tairix_log::{Field, FieldValue, Level};

use super::*;

const KEYBOARD: u32 = 0x8008_0008;
const MOUSE: u32 = 0x8008_0028;
const UNIT: u32 = 25;
const GIB: u64 = 1 << 30;

const SECOND: Tables = Tables::Walked(Stage::Second);
const FIRST: Tables = Tables::Walked(Stage::First);

/// A tree holding the mouse and then the keyboard, its unit's node whatever
/// `unit` finds.
struct Board {
    unit: fn(u32) -> Option<HwNode>,
}

/// A tree holding no unit.
static BOARD: Board = Board { unit: absent };
/// A tree whose unit keeps its registers past 16 GiB.
static HIGH: Board = Board { unit: high };
/// A tree whose unit keeps one register window below 4 GiB.
static LOW: Board = Board {
    unit: |_| Some(unit_at(&[16 * GIB, 0x3000_0000])),
};
/// A tree whose unit no judgement may look up.
static UNASKED: Board = Board { unit: unasked };

fn absent(_node: u32) -> Option<HwNode> {
    None
}

fn high(node: u32) -> Option<HwNode> {
    (node == UNIT).then(|| unit_at(&[16 * GIB, 16 * GIB + 0x3000]))
}

fn unasked(_node: u32) -> Option<HwNode> {
    panic!("no unit is looked up")
}

fn input(id: u32) -> HwNode {
    let mut node = HwNode::new(id, HW_NODE_ROOT_ID, HwDeviceClass::Input);
    node.push_match_key(HwMatchKey::virtio(
        tairix_virtio_input::VIRTIO_INPUT_DEVICE_ID,
    ))
    .expect("room for a key");
    node
}

fn unit_at(windows: &[u64]) -> HwNode {
    let mut node = HwNode::new(UNIT, HW_NODE_ROOT_ID, HwDeviceClass::Iommu);
    node.push_resource(HwResource::irq(7, 1))
        .expect("room for a line");
    for &base in windows {
        node.push_resource(HwResource::mmio(base, 0x1000))
            .expect("room for a window");
    }
    node
}

impl HwNodeLiveness for Board {
    fn is_live(&self, _node_id: u32) -> bool {
        false
    }
}

impl HwTreeSource for Board {
    fn generation(&self) -> Result<u64, Errno> {
        Ok(0)
    }

    fn snapshot(&self) -> Result<Vec<u8>, Errno> {
        let nodes = [input(MOUSE), input(KEYBOARD)];
        let count = u64::try_from(nodes.len()).expect("two nodes");
        let mut snapshot = HwTreeHeader::new(0, count).to_le_bytes().to_vec();
        for node in &nodes {
            snapshot.extend_from_slice(&node.to_le_bytes());
        }
        Ok(snapshot)
    }

    fn publish(&self, _parent_id: u32, _node: HwNode) -> Result<u32, Errno> {
        Err(Errno::NotImplemented)
    }

    fn remove(&self, _parent_id: u32, _node_id: u32) -> Result<Vec<u32>, Errno> {
        Err(Errno::NotImplemented)
    }

    fn node_endpoints(&self, _parent_id: u32, _node_id: u32) -> Result<NodeEndpoints, Errno> {
        Err(Errno::NotImplemented)
    }

    fn set_health(&self, _node_id: u32, _health: FaultDomainState) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn node(&self, node_id: u32) -> Result<Option<HwNode>, Errno> {
        Ok((self.unit)(node_id))
    }

    fn for_each_node(&self, _visit: &mut dyn FnMut(&HwNode)) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn settle(&self, _node_id: u32) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }

    fn mark_key_source(&self, _node_id: u32) -> Result<(), Errno> {
        Err(Errno::NotImplemented)
    }
}

fn event<'a>(audit: AuditEvent, fields: &'a [Field<'a>]) -> Event<'a> {
    Event {
        level: Level::Info,
        id: audit.id(),
        message: "",
        fields,
    }
}

/// A witness over the tree holding no unit, its registers unjudged.
fn witness_of(interrupts: Interrupts, tables: Tables, faults: Faults) -> TranslationWitness {
    TranslationWitness::new(
        Run {
            interrupts,
            tables,
            faults,
            registers: Registers::Unjudged,
        },
        &BOARD,
    )
}

/// A wired, stage-2 run over `tree` whose unit's registers lie at or above
/// `floor`.
fn placed(tree: &'static Board, floor: u64) -> TranslationWitness {
    TranslationWitness::new(
        Run {
            interrupts: Interrupts::Wired,
            tables: SECOND,
            faults: Faults::Served,
            registers: Registers::AtOrAbove(floor),
        },
        tree,
    )
}

fn see(witness: &TranslationWitness, audit: AuditEvent, fields: &[Field<'_>]) -> Verdict<Step> {
    witness.observe(&event(audit, fields), Stream::Audit)
}

fn passed(verdict: Verdict<Step>) -> bool {
    matches!(verdict, Verdict::Pass(_))
}

fn unit(outcome: &'static str, stopped: u64) -> [Field<'static>; 4] {
    record(outcome, SECOND, stopped, 0)
}

fn record(
    outcome: &'static str,
    tables: Tables,
    stopped: u64,
    refused: u64,
) -> [Field<'static>; 4] {
    [
        Field {
            key: "outcome",
            value: FieldValue::Str(outcome),
        },
        Field {
            key: "stage",
            value: FieldValue::Str(tables.name()),
        },
        Field {
            key: "stopped",
            value: FieldValue::UnsignedInt(stopped),
        },
        Field {
            key: "refused",
            value: FieldValue::UnsignedInt(refused),
        },
    ]
}

/// A stage-2 unit at `node` translating with nothing stopped or refused.
fn reported(node: u64) -> [Field<'static>; 5] {
    let [outcome, stage, stopped, refused] = record("translating", SECOND, 0, 0);
    [
        outcome,
        stage,
        stopped,
        refused,
        Field {
            key: "node",
            value: FieldValue::UnsignedInt(node),
        },
    ]
}

fn mastered(node: u32) -> [Field<'static>; 3] {
    [
        Field {
            key: "node",
            value: FieldValue::UnsignedInt(u64::from(node)),
        },
        Field {
            key: "master",
            value: FieldValue::Str("on"),
        },
        Field {
            key: "outcome",
            value: FieldValue::Str("applied"),
        },
    ]
}

const KEY: [Field<'static>; 1] = [Field {
    key: "kind",
    value: FieldValue::Str("key"),
}];

const REMAPPED: [Field<'static>; 1] = [Field {
    key: "outcome",
    value: FieldValue::Str("remapped"),
}];

const UNREMAPPED: [Field<'static>; 1] = [Field {
    key: "outcome",
    value: FieldValue::Str("unremapped"),
}];

fn unrouted(reason: &'static str) -> [Field<'static>; 3] {
    [
        Field {
            key: "node",
            value: FieldValue::UnsignedInt(7),
        },
        Field {
            key: "outcome",
            value: FieldValue::Str("faults_unrouted"),
        },
        Field {
            key: "reason",
            value: FieldValue::Str(reason),
        },
    ]
}

fn yes() -> bool {
    true
}

fn no() -> bool {
    false
}

#[test]
fn a_wired_run_passes_on_a_key_after_the_keyboard_is_granted_its_domain() {
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    let translating = unit("translating", 0);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &translating),
        Verdict::Pending
    );
    assert_eq!(
        see(&witness, AuditEvent::DmaBusMaster, &mastered(MOUSE)),
        Verdict::Pending
    );
    assert_eq!(
        see(&witness, AuditEvent::DmaBusMaster, &mastered(KEYBOARD)),
        Verdict::Pending
    );
    assert!(passed(see(&witness, AuditEvent::InputDelivered, &KEY)));
}

#[test]
fn a_key_before_the_keyboard_is_granted_fails_the_run() {
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    see(
        &witness,
        AuditEvent::DmaTranslationUnit,
        &unit("translating", 0),
    );
    see(&witness, AuditEvent::DmaBusMaster, &mastered(MOUSE));
    assert_eq!(
        see(&witness, AuditEvent::InputDelivered, &KEY),
        Verdict::Fail(Step::EarlyKey),
        "the mouse's grant is not the keyboard's"
    );
}

#[test]
fn the_keyboard_is_the_lowest_numbered_input_node() {
    assert_eq!(first_input_node(&BOARD), Some(KEYBOARD));
}

#[test]
fn any_other_unit_outcome_or_a_fault_fails_the_run() {
    for (outcome, stopped) in [("translating", 1), ("faults_unrouted", 0), ("hardware", 0)] {
        let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
        assert_eq!(
            see(
                &witness,
                AuditEvent::DmaTranslationUnit,
                &unit(outcome, stopped)
            ),
            Verdict::Fail(Step::Unit),
            "{outcome}, {stopped} stopped"
        );
    }
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationFault, &[]),
        Verdict::Fail(Step::Fault)
    );
}

#[test]
fn a_routing_record_on_a_board_on_wired_lines_fails_the_run() {
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Fail(Step::Routed)
    );
}

#[test]
fn a_remapping_board_needs_its_interrupts_remapped_before_any_grant() {
    let remapped = || {
        witness_of(
            Interrupts::Remapped {
                extended: Some(yes),
            },
            SECOND,
            Faults::Served,
        )
    };
    let translating = unit("translating", 0);
    let keys = mastered(KEYBOARD);

    let witness = remapped();
    see(&witness, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&witness, AuditEvent::DmaBusMaster, &keys),
        Verdict::Fail(Step::EarlyGrant)
    );

    let witness = remapped();
    see(&witness, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Pending
    );
    see(&witness, AuditEvent::DmaBusMaster, &keys);
    assert!(passed(see(&witness, AuditEvent::InputDelivered, &KEY)));

    let compatible = witness_of(
        Interrupts::Remapped { extended: Some(no) },
        SECOND,
        Faults::Served,
    );
    see(&compatible, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&compatible, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Fail(Step::Remapping),
        "remapped, but not in the mode the CPUs take"
    );
}

#[test]
fn a_remapping_the_cpus_take_in_any_mode_needs_no_mode_entered() {
    let witness = witness_of(
        Interrupts::Remapped { extended: None },
        SECOND,
        Faults::Served,
    );
    see(
        &witness,
        AuditEvent::DmaTranslationUnit,
        &unit("translating", 0),
    );
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Pending
    );
    see(&witness, AuditEvent::DmaBusMaster, &mastered(KEYBOARD));
    assert!(passed(see(&witness, AuditEvent::InputDelivered, &KEY)));
}

#[test]
fn a_unit_at_another_stage_or_naming_none_fails_the_run() {
    let witness = witness_of(Interrupts::Wired, FIRST, Faults::Served);
    assert_eq!(
        see(
            &witness,
            AuditEvent::DmaTranslationUnit,
            &unit("translating", 0)
        ),
        Verdict::Fail(Step::Stage),
        "a stage-1 run that translated at stage 2 proves nothing of stage 1"
    );
    let unnamed = [
        Field {
            key: "outcome",
            value: FieldValue::Str("translating"),
        },
        Field {
            key: "stopped",
            value: FieldValue::UnsignedInt(0),
        },
        Field {
            key: "refused",
            value: FieldValue::UnsignedInt(0),
        },
    ];
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &unnamed),
        Verdict::Fail(Step::Stage)
    );
    let first = record("translating", FIRST, 0, 0);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &first),
        Verdict::Pending
    );
}

#[test]
fn a_function_that_would_not_stop_fails_the_run() {
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    let refused = record("translating", SECOND, 0, 1);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &refused),
        Verdict::Fail(Step::Unit)
    );
}

#[test]
fn a_grant_before_the_unit_translates_fails_every_run() {
    let keys = mastered(KEYBOARD);
    for interrupts in [
        Interrupts::Wired,
        Interrupts::Remapped {
            extended: Some(yes),
        },
    ] {
        let witness = witness_of(interrupts, SECOND, Faults::Served);
        assert_eq!(
            see(&witness, AuditEvent::DmaBusMaster, &keys),
            Verdict::Fail(Step::EarlyGrant)
        );
    }
}

#[test]
fn remapping_before_the_unit_translates_fails_the_run() {
    let witness = witness_of(
        Interrupts::Remapped {
            extended: Some(yes),
        },
        SECOND,
        Faults::Served,
    );
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Fail(Step::Remapping)
    );
}

/// A board whose unit cannot remap must say so before any grant, and saying
/// it remapped is as wrong as saying nothing.
#[test]
fn an_unremapping_board_records_its_routing_before_any_grant() {
    let translating = unit("translating", 0);
    let keys = mastered(KEYBOARD);
    let witness = witness_of(Interrupts::Unremapped, SECOND, Faults::Served);
    see(&witness, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&witness, AuditEvent::DmaBusMaster, &keys),
        Verdict::Fail(Step::EarlyGrant)
    );

    let witness = witness_of(Interrupts::Unremapped, SECOND, Faults::Served);
    see(&witness, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &REMAPPED),
        Verdict::Fail(Step::Remapping)
    );

    let witness = witness_of(Interrupts::Unremapped, SECOND, Faults::Served);
    see(&witness, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&witness, AuditEvent::InterruptRemapping, &UNREMAPPED),
        Verdict::Pending
    );
    see(&witness, AuditEvent::DmaBusMaster, &keys);
    assert!(passed(see(&witness, AuditEvent::InputDelivered, &KEY)));
}

/// A unit that keeps its domains' translations itself is judged by that,
/// not by a stage of tables it walks.
#[test]
fn a_unit_keeping_its_own_translations_is_judged_by_that() {
    let witness = witness_of(Interrupts::Wired, Tables::Kept, Faults::Served);
    assert_eq!(
        see(
            &witness,
            AuditEvent::DmaTranslationUnit,
            &unit("translating", 0)
        ),
        Verdict::Fail(Step::Stage)
    );
    let kept = record("translating", Tables::Kept, 0, 0);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &kept),
        Verdict::Pending
    );
}

/// A unit nothing hears must say so, after it translates and once, for any
/// other reason failing the run; a run expecting its faults served fails on
/// it whatever the reason.
#[test]
fn a_unit_nothing_hears_says_so_once_and_only_where_expected() {
    let translating = record("translating", Tables::Kept, 0, 0);
    let keys = mastered(KEYBOARD);
    let no_line = unrouted("no_line");
    let run = || {
        let witness = witness_of(Interrupts::Unremapped, Tables::Kept, Faults::Unheard);
        see(&witness, AuditEvent::DmaTranslationUnit, &translating);
        witness
    };

    let witness = run();
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &no_line),
        Verdict::Pending
    );
    see(&witness, AuditEvent::InterruptRemapping, &UNREMAPPED);
    see(&witness, AuditEvent::DmaBusMaster, &keys);
    assert!(passed(see(&witness, AuditEvent::InputDelivered, &KEY)));

    let witness = run();
    see(&witness, AuditEvent::InterruptRemapping, &UNREMAPPED);
    see(&witness, AuditEvent::DmaBusMaster, &keys);
    assert_eq!(
        see(&witness, AuditEvent::InputDelivered, &KEY),
        Verdict::Fail(Step::Unheard),
        "the unit never said"
    );

    let witness = run();
    see(&witness, AuditEvent::DmaTranslationUnit, &no_line);
    assert_eq!(
        see(&witness, AuditEvent::DmaTranslationUnit, &no_line),
        Verdict::Fail(Step::Unrouted),
        "twice"
    );
    assert_eq!(
        see(&run(), AuditEvent::DmaTranslationUnit, &unrouted("refused")),
        Verdict::Fail(Step::Unrouted)
    );
    let early = witness_of(Interrupts::Unremapped, Tables::Kept, Faults::Unheard);
    assert_eq!(
        see(&early, AuditEvent::DmaTranslationUnit, &no_line),
        Verdict::Fail(Step::Unrouted),
        "before it translates"
    );
    let served = witness_of(Interrupts::Unremapped, Tables::Kept, Faults::Served);
    see(&served, AuditEvent::DmaTranslationUnit, &translating);
    assert_eq!(
        see(&served, AuditEvent::DmaTranslationUnit, &no_line),
        Verdict::Fail(Step::Unit)
    );
}

#[test]
fn records_off_the_audit_stream_are_not_judged() {
    let witness = witness_of(Interrupts::Wired, SECOND, Faults::Served);
    let keys = mastered(KEYBOARD);
    let records: [(AuditEvent, &[Field<'static>]); 3] = [
        (AuditEvent::DmaTranslationFault, &[]),
        (AuditEvent::DmaBusMaster, &keys),
        (AuditEvent::InputDelivered, &KEY),
    ];
    for (audit, fields) in records {
        assert_eq!(
            witness.observe(&event(audit, fields), Stream::Log),
            Verdict::Pending,
            "a process cannot forge the kernel's record"
        );
    }
}

#[test]
fn a_unit_translates_from_registers_at_or_above_its_floor() {
    let translating = reported(u64::from(UNIT));
    let report = event(AuditEvent::DmaTranslationUnit, &translating);
    assert!(registers_from(&report, 4 * GIB, high));
    assert!(
        registers_from(&report, 16 * GIB, high),
        "the floor is inclusive"
    );
    assert!(
        !registers_from(&report, 4 * GIB, LOW.unit),
        "one window below"
    );
    assert!(registers_from(&report, 0, |_| Some(unit_at(&[0x301_0000]))));
}

#[test]
fn a_unit_with_no_window_or_no_node_fails_wherever_the_floor() {
    let translating = reported(u64::from(UNIT));
    let report = event(AuditEvent::DmaTranslationUnit, &translating);
    assert!(
        !registers_from(&report, 0, |_| Some(unit_at(&[]))),
        "a line alone"
    );
    assert!(!registers_from(&report, 0, absent), "not in the tree");
    let unnamed = record("translating", SECOND, 0, 0);
    assert!(!registers_from(
        &event(AuditEvent::DmaTranslationUnit, &unnamed),
        0,
        |_| Some(unit_at(&[GIB]))
    ));
    let wide = reported(u64::from(u32::MAX) + 1);
    assert!(!registers_from(
        &event(AuditEvent::DmaTranslationUnit, &wide),
        0,
        |_| Some(unit_at(&[GIB]))
    ));
}

#[test]
fn a_run_placing_its_units_registers_fails_a_unit_translating_from_below_them() {
    let translating = reported(u64::from(UNIT));
    assert_eq!(
        see(
            &placed(&HIGH, 4 * GIB),
            AuditEvent::DmaTranslationUnit,
            &translating
        ),
        Verdict::Pending
    );
    assert_eq!(
        see(
            &placed(&LOW, 4 * GIB),
            AuditEvent::DmaTranslationUnit,
            &translating
        ),
        Verdict::Fail(Step::Registers),
        "one window below"
    );
    assert_eq!(
        see(
            &placed(&BOARD, 0),
            AuditEvent::DmaTranslationUnit,
            &translating
        ),
        Verdict::Fail(Step::Registers),
        "a unit the tree does not hold"
    );
}

#[test]
fn only_a_unit_translating_is_judged_by_its_registers() {
    let witness = placed(&UNASKED, 4 * GIB);
    assert_eq!(
        see(
            &witness,
            AuditEvent::DmaTranslationUnit,
            &unit("stopped", 1)
        ),
        Verdict::Fail(Step::Unit)
    );
    assert_eq!(
        see(&witness, AuditEvent::InputDelivered, &KEY),
        Verdict::Fail(Step::EarlyKey)
    );
}
