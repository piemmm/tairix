//! How a device the kernel drives itself — a bootstrap-floor disk — takes its
//! interrupt: bound to the kernel's process with the drivers that may share
//! its line, configured and armed, then waited on.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::driver::mmio::RegisterBlock;
use tairix_abi::driver::timing::{CompletionWait, Delay};
use tairix_abi::driver::CompletionSignal;
use tairix_abi::{HwNode, HwResourceKind, IrqGate, IrqHandle, MmioMapper, RegisterWindow};
use tairix_kernel_core::waitq::deadline_for;
use tairix_kernel_core::{park_until, wait_now_ns, FallbackPark, IrqParkWaiter};
use tairix_kernel_irq::{Gate, IrqController, IrqTable, LineWait, Sharer, Trigger};
use tairix_kernel_sec::captable::ProcessId;
use tairix_log::Sink;
use tairix_sync::SpinLock;

/// The one wired interrupt line `node` states, and how it signals.
///
/// # Errors
///
/// The node states no wired line, or more than one, which is ambiguous; a
/// message-signalled line is no wire.
pub fn node_line(node: &HwNode) -> Result<(u32, Trigger), &'static str> {
    let mut wired = node
        .resources()
        .iter()
        .filter(|resource| resource.kind() == Some(HwResourceKind::Irq) && !resource.is_message());
    let line = wired
        .next()
        .ok_or("floor: the node states no interrupt line")?;
    if wired.next().is_some() || line.length() != 1 {
        return Err("floor: the node states more than one interrupt line");
    }
    let number = u32::try_from(line.base())
        .map_err(|_| "floor: the node's interrupt line is out of range")?;
    let trigger = if line.is_edge_triggered() {
        Trigger::Edge
    } else {
        Trigger::Level
    };
    Ok((number, trigger))
}

/// A device another node wires to the line `node_line` gave, which may share
/// it with the kernel: its node, and the interrupt gate it states inside a
/// register window of its own. `None` for a node not on the line, or one
/// stating no gate inside one of its own windows, which may not.
#[must_use]
pub fn line_sharer(other: &HwNode, line: u32) -> Option<(u32, IrqGate)> {
    let resources = other.resources();
    let wired = resources.iter().any(|resource| {
        resource.kind() == Some(HwResourceKind::Irq)
            && !resource.is_message()
            && resource.spans(u64::from(line), 1)
    });
    if !wired {
        return None;
    }
    let gate = resources.iter().find_map(|resource| resource.gate().ok())?;
    resources
        .iter()
        .any(|resource| {
            resource.kind() == Some(HwResourceKind::Mmio)
                && resource.spans(gate.enables, IrqGate::REGISTER_LEN)
                && resource.spans(gate.status, IrqGate::REGISTER_LEN)
        })
        .then_some((other.id(), gate))
}

/// Map each of `candidates` ([`line_sharer`]) through `map`, as the drivers
/// the kernel lets share its line: what lies between the two registers of each
/// gate, whatever the size of its device's window. One whose gate cannot be
/// mapped cannot be silenced, and so does not share.
#[must_use]
pub fn map_sharers(candidates: &[(u32, IrqGate)], map: &dyn MmioMapper) -> Vec<Sharer> {
    candidates
        .iter()
        .filter_map(|&(node, gate)| Some(Sharer::new(node, Box::new(MappedGate::map(gate, map)?))))
        .collect()
}

/// A sharing driver's device's interrupt gate, through a kernel mapping of it.
struct MappedGate {
    registers: SpinLock<RegisterWindow>,
    /// The enables' offset in the mapping.
    enables: usize,
    /// The status's offset in the mapping.
    status: usize,
}

impl MappedGate {
    fn map(gate: IrqGate, map: &dyn MmioMapper) -> Option<Self> {
        let base = gate.enables.min(gate.status);
        let offset = |register: u64| usize::try_from(register - base).ok();
        let (enables, status) = (offset(gate.enables)?, offset(gate.status)?);
        let len = usize::try_from(IrqGate::REGISTER_LEN)
            .ok()
            .and_then(|register| enables.max(status).checked_add(register))?;
        Some(Self {
            registers: SpinLock::new(map.map_window(base, len).ok()?),
            enables,
            status,
        })
    }
}

impl Gate for MappedGate {
    fn raised(&self) -> bool {
        let registers = self.registers.lock();
        // A device that will not say is asked through its driver.
        registers
            .read32(self.status)
            .and_then(|status| Ok(status & registers.read32(self.enables)? != 0))
            .unwrap_or(true)
    }

    fn shut(&self) {
        let registers = self.registers.lock();
        // Read back, so the device has taken the write before the line is
        // unmasked; a register that refuses either is one the device left.
        let _ = registers
            .write32(self.enables, 0)
            .and_then(|()| registers.read32(self.enables));
    }
}

/// A host-opened floor driver's completion wait: parked on its device's line,
/// its timed waits parked until their deadlines and spun only where the
/// scheduler cannot park the caller.
pub struct FloorCompletion {
    waiter: IrqParkWaiter,
    spin: fn(u32),
}

impl FloorCompletion {
    /// Park on `waiter`'s line, and time a wait with the port's `spin` where
    /// no park is possible.
    #[must_use]
    pub fn new(waiter: IrqParkWaiter, spin: fn(u32)) -> Self {
        Self { waiter, spin }
    }
}

impl CompletionWait for FloorCompletion {
    fn await_irq(&self, budget_ns: u64) -> CompletionSignal {
        self.waiter.await_completion(budget_ns).into()
    }

    fn serviced(&self) {
        self.waiter.serviced();
    }

    fn idle(&self) {
        self.waiter.idle();
    }

    fn active(&self) {
        self.waiter.active();
    }
}

impl Delay for FloorCompletion {
    fn delay_us(&self, us: u32) {
        let span_ns = u64::from(us) * tairix_abi::time::NANOS_PER_MICRO;
        let parked =
            wait_now_ns().is_some_and(|now| park_until(deadline_for(now, span_ns)).is_ok());
        if !parked {
            (self.spin)(us);
        }
    }

    fn now_us(&self) -> u64 {
        wait_now_ns().map_or(0, |ns| ns / tairix_abi::time::NANOS_PER_MICRO)
    }
}

/// Where a port's floor devices take their interrupts.
#[derive(Clone, Copy)]
pub struct LineHost {
    /// The table device interrupts fire into.
    pub table: &'static IrqTable,
    /// The controller lines are configured and re-armed through.
    pub controller: &'static (dyn IrqController + Sync),
    /// The park a wait takes where the scheduler cannot park it.
    pub park: FallbackPark,
}

impl LineHost {
    /// Bind `line` to `owner` with the drivers of `sharers` free to join it,
    /// and arm it, first making it signal by `trigger` where it is wired; a
    /// message-signalled line has none. A line that cannot be armed is
    /// unbound again.
    ///
    /// # Errors
    ///
    /// The step that failed.
    pub fn bind(
        self,
        line: u32,
        trigger: Option<Trigger>,
        owner: ProcessId,
        sharers: Vec<Sharer>,
    ) -> Result<ArmedLine, &'static str> {
        let handle = self
            .table
            .bind_kernel(line, trigger, owner, sharers)
            .map_err(|_| "floor: bind the device line")?
            .handle;
        // The trigger is configured while the line is still masked.
        let armed = trigger
            .map_or(Ok(()), |trigger| self.controller.set_trigger(line, trigger))
            .and_then(|()| self.controller.rearm(line));
        if armed.is_err() {
            self.table.release_binding(handle, owner, self.controller);
            return Err("floor: arm the device line");
        }
        Ok(ArmedLine {
            host: self,
            handle,
            owner,
        })
    }
}

/// A device interrupt bound to its owner and armed for its first completion.
pub struct ArmedLine {
    host: LineHost,
    handle: IrqHandle,
    owner: ProcessId,
}

impl ArmedLine {
    /// The table the line fires into.
    #[must_use]
    pub fn table(&self) -> &'static IrqTable {
        self.host.table
    }

    /// The owner's binding of the line.
    #[must_use]
    pub fn handle(&self) -> IrqHandle {
        self.handle
    }

    /// The waiter the line's owner parks on for its completions, recording a
    /// late wake through `audit`.
    #[must_use]
    pub fn waiter(&self, audit: &'static (dyn Sink + Sync)) -> IrqParkWaiter {
        IrqParkWaiter::new(
            self.host.table,
            self.handle,
            self.owner,
            self.host.controller,
            Some(self.host.park),
            audit,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::boxed::Box;
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::vec::Vec;

    use tairix_abi::driver::timing::Delay;
    use tairix_abi::{HwDeviceClass, HwNode, HwResource, IrqHandle};
    use tairix_kernel_irq::{IrqController, IrqTable, MaskError, Trigger};
    use tairix_kernel_sec::captable::ProcessId;

    use super::{line_sharer, map_sharers, node_line, FloorCompletion, LineHost};
    use crate::test_support::{NoRegisters, NullSink, RegisterFile};
    use tairix_abi::IrqGate;

    const OWNER: ProcessId = ProcessId(7);
    const LINE: u32 = 5;

    /// A controller recording what it was asked, refusing a re-arm when told.
    struct Recorder {
        calls: Mutex<Vec<&'static str>>,
        refuse_rearm: bool,
    }

    impl IrqController for Recorder {
        fn mask(&self, _line: u32) -> Result<(), MaskError> {
            Ok(())
        }

        fn rearm(&self, _line: u32) -> Result<(), MaskError> {
            self.calls.lock().unwrap().push("rearm");
            if self.refuse_rearm {
                Err(MaskError::Unsupported)
            } else {
                Ok(())
            }
        }

        fn set_trigger(&self, _line: u32, trigger: Trigger) -> Result<(), MaskError> {
            self.calls.lock().unwrap().push(match trigger {
                Trigger::Level => "level",
                Trigger::Edge => "edge",
            });
            Ok(())
        }
    }

    fn park(_table: &IrqTable, _handle: IrqHandle) {}

    fn host(refuse_rearm: bool) -> (LineHost, &'static Recorder) {
        let recorder: &'static Recorder = tairix_kernel_core::forever(Box::new(Recorder {
            calls: Mutex::new(Vec::new()),
            refuse_rearm,
        }));
        let host = LineHost {
            table: tairix_kernel_core::forever(Box::new(IrqTable::new(31))),
            controller: recorder,
            park,
        };
        (host, recorder)
    }

    #[test]
    fn a_wired_line_is_configured_before_it_is_armed() {
        let (host, recorder) = host(false);
        let armed = host
            .bind(LINE, Some(Trigger::Level), OWNER, Vec::new())
            .unwrap();
        assert_eq!(*recorder.calls.lock().unwrap(), ["level", "rearm"]);
        assert_eq!(
            host.table.lookup(armed.handle()).map(|entry| entry.owner),
            Some(OWNER)
        );
    }

    #[test]
    fn a_message_signalled_line_is_armed_with_no_trigger() {
        let (host, recorder) = host(false);
        host.bind(LINE, None, OWNER, Vec::new()).unwrap();
        assert_eq!(*recorder.calls.lock().unwrap(), ["rearm"]);
    }

    #[test]
    fn a_line_that_cannot_be_armed_is_unbound_again() {
        let (host, _) = host(true);
        assert!(host
            .bind(LINE, Some(Trigger::Level), OWNER, Vec::new())
            .is_err());
        assert!(host
            .table
            .bind_kernel(LINE, None, OWNER, Vec::new())
            .is_ok());
    }

    fn node_with(resources: &[HwResource]) -> HwNode {
        let mut node = HwNode::new(3, 0, HwDeviceClass::Storage);
        for &resource in resources {
            node.push_resource(resource).expect("room");
        }
        node
    }

    /// Regression: the SD bring-up re-read the raw tree for the first node of
    /// its kind instead of taking its own node's line, so a second such host
    /// would have bound the first's.
    #[test]
    fn a_node_s_one_wired_line_is_taken_with_its_trigger() {
        let window = HwResource::mmio(0x1000_0000, 0x100);
        assert_eq!(
            node_line(&node_with(&[window, HwResource::irq_at(126, 0)])),
            Ok((126, Trigger::Level))
        );
        assert_eq!(
            node_line(&node_with(&[HwResource::edge_irq_at(40, 0)])),
            Ok((40, Trigger::Edge))
        );
        assert_eq!(
            node_line(&node_with(&[
                HwResource::message_irq(90, 0),
                HwResource::irq_at(41, 1)
            ])),
            Ok((41, Trigger::Level)),
            "a message-signalled line is no wire"
        );
    }

    #[test]
    fn a_node_stating_no_wired_line_or_several_is_refused() {
        for resources in [
            &[][..],
            &[HwResource::message_irq(90, 0)],
            &[HwResource::irq_at(41, 0), HwResource::irq_at(42, 1)],
            &[HwResource::irq(41, 2)],
            &[HwResource::irq_at(u64::from(u32::MAX) + 1, 0)],
        ] {
            assert!(node_line(&node_with(resources)).is_err(), "{resources:?}");
        }
    }

    const SHARER: u32 = 4;
    const SHARER_WINDOW: u64 = 0xFE30_0000;
    const GATE: IrqGate = IrqGate {
        enables: SHARER_WINDOW + 0x38,
        status: SHARER_WINDOW + 0x30,
    };

    /// The node of a device on `line` stating `gate`.
    fn sharer_on(line: u64, gate: IrqGate) -> HwNode {
        let mut node = HwNode::new(SHARER, 0, HwDeviceClass::Bus);
        for resource in [
            HwResource::mmio(SHARER_WINDOW, 0x100),
            HwResource::irq_at(line, 0),
            HwResource::irq_gate(gate),
        ] {
            node.push_resource(resource).expect("room");
        }
        node
    }

    #[test]
    fn a_device_on_the_line_stating_a_gate_in_its_own_window_may_share_it() {
        assert_eq!(
            line_sharer(&sharer_on(126, GATE), 126),
            Some((SHARER, GATE))
        );
        assert_eq!(
            line_sharer(&sharer_on(127, GATE), 126),
            None,
            "another line"
        );
        for gate in [
            IrqGate {
                enables: 0xFE40_0038,
                ..GATE
            },
            IrqGate {
                status: 0xFE40_0030,
                ..GATE
            },
        ] {
            assert_eq!(
                line_sharer(&sharer_on(126, gate), 126),
                None,
                "a register outside its own windows is another device's"
            );
        }
        let mut silent = HwNode::new(SHARER, 0, HwDeviceClass::Bus);
        silent
            .push_resource(HwResource::irq_at(126, 0))
            .expect("room");
        assert_eq!(
            line_sharer(&silent, 126),
            None,
            "nothing to silence it with"
        );
    }

    #[test]
    fn a_mapped_sharer_raises_its_line_while_what_it_enables_is_signalled() {
        let registers = RegisterFile::new(SHARER_WINDOW, 0x100, 0);
        let sharers = map_sharers(&[(SHARER, GATE)], &registers);
        let raised = |status, enables| {
            registers.set(0x30, status);
            registers.set(0x38, enables);
            sharers[0].gate.raised()
        };
        assert!(raised(0b0110, 0b0010));
        assert!(!raised(0b0100, 0b0010), "nothing it signals is enabled");
        assert!(!raised(0, u32::MAX), "nothing to signal");
        assert!(!raised(u32::MAX, 0), "nothing enabled");
    }

    #[test]
    fn a_mapped_sharer_is_silenced_through_its_gate_alone() {
        let registers = RegisterFile::new(SHARER_WINDOW, 0x100, u32::MAX);
        let sharers = map_sharers(&[(SHARER, GATE)], &registers);
        assert_eq!(sharers.len(), 1);
        assert_eq!(sharers[0].node, SHARER);
        assert_eq!(
            registers.asked(),
            [(GATE.status, 12)],
            "its gate mapped, not its window"
        );
        sharers[0].gate.shut();
        assert!(!sharers[0].gate.raised());
        assert_eq!(registers.word(0x38), 0, "the signal enables cleared");
        for beside in [0x30, 0x34, 0x3C] {
            assert_eq!(registers.word(beside), u32::MAX, "and nothing beside them");
        }
        assert!(
            map_sharers(&[(SHARER, GATE)], &NoRegisters).is_empty(),
            "a window that cannot be mapped cannot be silenced, so does not share"
        );
    }

    std::thread_local! {
        static SPUN_US: Cell<u32> = const { Cell::new(0) };
    }

    fn record_spin(us: u32) {
        SPUN_US.with(|spun| spun.set(spun.get() + us));
    }

    /// Where no wait clock is installed, as on the host, a timed wait cannot
    /// park and is the port's spin instead.
    #[test]
    fn a_wait_that_cannot_park_is_spun() {
        let (host, _) = host(false);
        let armed = host
            .bind(LINE, Some(Trigger::Level), OWNER, Vec::new())
            .unwrap();
        let audit: &'static NullSink = &NullSink;
        let wait = FloorCompletion::new(armed.waiter(audit), record_spin);
        wait.delay_us(250);
        assert_eq!(SPUN_US.with(Cell::get), 250);
    }
}
