//! The witness a DMA-translation vertical judges its run by (`plans/IOMMU.md`).
//!
//! The run passes once `InputDelivered` `kind=key` follows `DmaTranslationUnit`
//! `outcome=translating` keeping its translations where the run asks (the
//! stage its tables are walked at, or the unit's own), from registers where
//! the run places them, with `stopped=0` and `refused=0`; the fault routing
//! the run expects; the interrupt routing the board's unit leads to; and the
//! keyboard's `DmaBusMaster` `master=on` `outcome=applied`. Any other unit
//! outcome, stage or register placement, a `faults_unrouted` the run does not
//! expect (or one it does that never comes), a routing record the board should
//! not write, a translation fault, a grant before the unit translates (and,
//! where routing is recorded, before it is), or a key before the keyboard was
//! granted fails it.
//!
//! The keyboard is the lowest-numbered virtio-input node, read off the tree
//! once the unit reports translating, when the tree is whole.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tairix_abi::{snapshot_nodes, HwMatchKey, HwNode, HwResourceKind};
use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_witness::{field_str, field_u64};
use tairix_kernel_core::{AuditEvent, HwTreeSource};
pub use tairix_kernel_iommu_api::{Stage, Tables};
use tairix_log::Event;

tairix_itest_finisher::failure_table! {
    /// Where a DMA-translation run failed.
    pub enum Step {
        /// The unit reported anything but translating with nothing stopped or
        /// refused.
        Unit = 1 => "the unit reported other than translating with nothing stopped or refused",
        /// Routing was recorded otherwise than the board needs.
        Remapping = 2 => "interrupt routing was recorded otherwise than the board needs",
        /// The unit refused a device's access.
        Fault = 3 => "the unit refused a device's access",
        /// A key came before the keyboard's grant.
        EarlyKey = 4 => "a key arrived before the keyboard was granted its domain",
        /// A grant came before the unit translated, or before routing was
        /// recorded where it must be.
        EarlyGrant = 5 =>
            "a device was granted bus mastering before the unit translated or interrupts were routed",
        /// The unit translated at another stage.
        Stage = 6 => "the unit translated at a stage the run did not ask for",
        /// The unit's registers lie below where the run places them.
        Registers = 7 =>
            "the unit translated from registers below where the run places them, or none the tree holds",
        /// The unit said its faults go unheard other than once, for want of a
        /// line, after it translated.
        Unrouted = 8 =>
            "the unit said its faults go unheard other than once, for want of a line, after it translated",
        /// The key came before the unit said nothing hears its faults.
        Unheard = 9 => "a key arrived before the unit said nothing hears its faults",
        /// A board on wired lines recorded a routing.
        Routed = 10 => "a board on wired lines recorded an interrupt routing",
    }
}

/// How the board's device interrupts reach a CPU.
#[derive(Copy, Clone)]
pub enum Interrupts {
    /// Through the unit's remapping, which must report `remapped` before any
    /// device is granted.
    Remapped {
        /// Whether the CPUs run in the mode the remapping delivers in, where it
        /// has one; `None` where they take what it delivers in any mode.
        extended: Option<fn() -> bool>,
    },
    /// As messages no unit can remap, the board's unit having no remapping:
    /// the routing must report `unremapped` before any device is granted.
    Unremapped,
    /// On wired lines no unit remaps: no routing record may appear.
    Wired,
}

impl Interrupts {
    /// The routing outcome the board records, where it records one.
    const fn routed(self) -> Option<&'static str> {
        match self {
            Self::Remapped { .. } => Some("remapped"),
            Self::Unremapped => Some("unremapped"),
            Self::Wired => None,
        }
    }
}

/// Where the unit's faults reach the kernel.
#[derive(Copy, Clone, Eq, PartialEq)]
pub enum Faults {
    /// On a line or message the kernel serves.
    Served,
    /// Nowhere the platform describes: once the unit translates it must say
    /// its faults have no line (`faults_unrouted` `reason=no_line`), once.
    Unheard,
}

/// Where a unit's registers must lie.
#[derive(Copy, Clone)]
pub enum Registers {
    /// Wherever the platform puts them: not judged.
    Unjudged,
    /// In the unit's node, which the tree holds, every window at or above this
    /// address.
    AtOrAbove(u64),
}

/// What a run proves of its unit.
#[derive(Copy, Clone)]
pub struct Run {
    /// How the board's interrupts reach a CPU.
    pub interrupts: Interrupts,
    /// Where the unit keeps its translations.
    pub tables: Tables,
    /// Where the unit's faults reach the kernel.
    pub faults: Faults,
    /// Where the unit's registers lie.
    pub registers: Registers,
}

/// The witness: the order of the records a run must write, read with the tree
/// the boot serves.
pub struct TranslationWitness {
    run: Run,
    tree: &'static dyn HwTreeSource,
    /// The unit reported translating.
    translating: AtomicBool,
    /// The unit said nothing hears its faults.
    unheard: AtomicBool,
    /// The board recorded its routing.
    routed: AtomicBool,
    /// The keyboard's node, or [`NO_NODE`].
    keyboard: AtomicU32,
    /// The keyboard was granted bus mastering.
    keyboard_mastered: AtomicBool,
}

/// No keyboard found yet.
const NO_NODE: u32 = u32::MAX;

impl TranslationWitness {
    /// A witness for `run`, reading the keyboard and the unit off `tree`.
    #[must_use]
    pub const fn new(run: Run, tree: &'static dyn HwTreeSource) -> Self {
        Self {
            run,
            tree,
            translating: AtomicBool::new(false),
            unheard: AtomicBool::new(false),
            routed: AtomicBool::new(false),
            keyboard: AtomicU32::new(NO_NODE),
            keyboard_mastered: AtomicBool::new(false),
        }
    }

    /// The unit's report.
    fn unit(&self, event: &Event<'_>) -> Verdict<Step> {
        let outcome = field_str(event, "outcome");
        if self.run.faults == Faults::Unheard && outcome == Some("faults_unrouted") {
            return if field_str(event, "reason") != Some("no_line")
                || !self.translating.load(Ordering::Acquire)
                || self.unheard.swap(true, Ordering::AcqRel)
            {
                Verdict::Fail(Step::Unrouted)
            } else {
                Verdict::Pending
            };
        }
        if outcome != Some("translating") {
            return Verdict::Fail(Step::Unit);
        }
        if !self.registers_placed(event) {
            return Verdict::Fail(Step::Registers);
        }
        if field_u64(event, "stopped") != Some(0) || field_u64(event, "refused") != Some(0) {
            return Verdict::Fail(Step::Unit);
        }
        if field_str(event, "stage") != Some(self.run.tables.name()) {
            return Verdict::Fail(Step::Stage);
        }
        let keyboard = first_input_node(self.tree).unwrap_or(NO_NODE);
        self.keyboard.store(keyboard, Ordering::Release);
        self.translating.store(true, Ordering::Release);
        Verdict::Pending
    }

    /// Whether the unit `event` reports translating keeps its registers where
    /// the run places them.
    fn registers_placed(&self, event: &Event<'_>) -> bool {
        match self.run.registers {
            Registers::Unjudged => true,
            Registers::AtOrAbove(floor) => {
                registers_from(event, floor, |node| self.tree.node(node).ok().flatten())
            }
        }
    }

    /// The board's record of how interrupts are routed.
    fn routing(&self, event: &Event<'_>) -> Verdict<Step> {
        let Some(wanted) = self.run.interrupts.routed() else {
            return Verdict::Fail(Step::Routed);
        };
        let extended = match self.run.interrupts {
            Interrupts::Remapped {
                extended: Some(entered),
            } => entered(),
            _ => true,
        };
        if field_str(event, "outcome") != Some(wanted)
            || !self.translating.load(Ordering::Acquire)
            || !extended
        {
            return Verdict::Fail(Step::Remapping);
        }
        self.routed.store(true, Ordering::Release);
        Verdict::Pending
    }

    /// A function granted bus mastering.
    fn granted(&self, event: &Event<'_>) -> Verdict<Step> {
        let routing = self.run.interrupts.routed().is_some();
        if !self.translating.load(Ordering::Acquire)
            || (routing && !self.routed.load(Ordering::Acquire))
        {
            return Verdict::Fail(Step::EarlyGrant);
        }
        let keyboard = u64::from(self.keyboard.load(Ordering::Acquire));
        if field_u64(event, "node") == Some(keyboard)
            && field_str(event, "outcome") == Some("applied")
        {
            self.keyboard_mastered.store(true, Ordering::Release);
        }
        Verdict::Pending
    }

    /// The first key delivered.
    fn key(&self) -> Verdict<Step> {
        if !self.keyboard_mastered.load(Ordering::Acquire) {
            return Verdict::Fail(Step::EarlyKey);
        }
        if self.run.faults == Faults::Unheard && !self.unheard.load(Ordering::Acquire) {
            return Verdict::Fail(Step::Unheard);
        }
        Verdict::Pass("a key arrived through the keyboard's own domain")
    }
}

impl Witness for TranslationWitness {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.id == AuditEvent::DmaTranslationUnit.id() {
            self.unit(event)
        } else if event.id == AuditEvent::InterruptRemapping.id() {
            self.routing(event)
        } else if event.id == AuditEvent::DmaTranslationFault.id() {
            Verdict::Fail(Step::Fault)
        } else if event.id == AuditEvent::DmaBusMaster.id()
            && field_str(event, "master") == Some("on")
        {
            self.granted(event)
        } else if event.id == AuditEvent::InputDelivered.id()
            && field_str(event, "kind") == Some("key")
        {
            self.key()
        } else {
            Verdict::Pending
        }
    }
}

/// Whether the unit `event` names keeps every register window at or above
/// `floor`, `unit` finding its node. A unit with no window, or no node, does
/// not.
fn registers_from(event: &Event<'_>, floor: u64, unit: impl FnOnce(u32) -> Option<HwNode>) -> bool {
    field_u64(event, "node")
        .and_then(|node| u32::try_from(node).ok())
        .and_then(unit)
        .is_some_and(|node| {
            let mut windows = node
                .resources()
                .iter()
                .filter(|resource| resource.kind() == Some(HwResourceKind::Mmio))
                .peekable();
            windows.peek().is_some() && windows.all(|window| window.base() >= floor)
        })
}

/// The lowest-numbered virtio-input node in `tree`: the keyboard, the first
/// input function a probe publishes.
fn first_input_node(tree: &dyn HwTreeSource) -> Option<u32> {
    let snapshot = tree.snapshot().ok()?;
    let key = HwMatchKey::virtio(tairix_virtio_input::VIRTIO_INPUT_DEVICE_ID);
    snapshot_nodes(&snapshot)?
        .filter(|node| node.match_keys().contains(&key))
        .map(|node| node.id())
        .min()
}

#[cfg(test)]
mod tests;
