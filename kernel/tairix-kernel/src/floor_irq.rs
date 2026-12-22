//! How a device the kernel drives itself — a bootstrap-floor disk — takes its
//! interrupt: bound to the kernel's process with the drivers that may share
//! its line, configured and armed, then waited on.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::driver::mmio::RegisterBlock;
use tairix_abi::driver::timing::{CompletionWait, Delay};
use tairix_abi::driver::CompletionSignal;
use tairix_abi::{HwNode, HwResourceKind, IrqHandle, IrqQuiesce, MmioMapper, RegisterWindow};
use tairix_kernel_core::waitq::deadline_for;
use tairix_kernel_core::{park_until, wait_now_ns, FallbackPark, IrqParkWaiter};
use tairix_kernel_irq::{IrqController, IrqTable, LineWait, Quiesce, Sharer, Trigger};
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
/// it with the kernel: its node, and the interrupt quiesce it states inside a
/// register window of its own. `None` for a node not on the line, or one
/// stating no quiesce inside its own windows, which may not.
#[must_use]
pub fn line_sharer(other: &HwNode, line: u32) -> Option<(u32, IrqQuiesce)> {
    let resources = other.resources();
    let wired = resources.iter().any(|resource| {
        resource.kind() == Some(HwResourceKind::Irq)
            && !resource.is_message()
            && resource.spans(u64::from(line), 1)
    });
    if !wired {
        return None;
    }
    let quiesce = resources
        .iter()
        .find_map(|resource| resource.quiesce().ok())?;
    resources
        .iter()
        .any(|resource| {
            resource.kind() == Some(HwResourceKind::Mmio) && resource.spans(quiesce.address, 4)
        })
        .then_some((other.id(), quiesce))
}

/// Map each of `candidates` ([`line_sharer`]) through `map`, as the drivers
/// the kernel lets share its line: the one register each quiesce writes,
/// whatever the size of its device's window. One whose register cannot be
/// mapped cannot be silenced, and so does not share.
#[must_use]
pub fn map_sharers(candidates: &[(u32, IrqQuiesce)], map: &dyn MmioMapper) -> Vec<Sharer> {
    candidates
        .iter()
        .filter_map(|&(node, quiesce)| {
            let register = map.map_window(quiesce.address, 4).ok()?;
            Some(Sharer {
                node,
                quiesce: Box::new(MappedQuiesce {
                    register: SpinLock::new(register),
                    value: quiesce.value,
                }),
            })
        })
        .collect()
}

/// A sharing driver's device, silenced through a kernel mapping of the
/// register its node's quiesce names.
struct MappedQuiesce {
    register: SpinLock<RegisterWindow>,
    value: u32,
}

impl Quiesce for MappedQuiesce {
    fn apply(&self) {
        let register = self.register.lock();
        // Read back, so the device has taken the write before the line is
        // unmasked; a register that refuses either is one the device left.
        let _ = register
            .write32(0, self.value)
            .and_then(|()| register.read32(0));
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
            .bind_kernel(line, owner, sharers)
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
    use tairix_abi::IrqQuiesce;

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
        assert!(host.table.bind_kernel(LINE, OWNER, Vec::new()).is_ok());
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

    /// The node of a device on `line` stating its quiesce at `address`.
    fn sharer_on(line: u64, address: u64) -> HwNode {
        let mut node = HwNode::new(SHARER, 0, HwDeviceClass::Bus);
        for resource in [
            HwResource::mmio(SHARER_WINDOW, 0x100),
            HwResource::irq_at(line, 0),
            HwResource::irq_quiesce(IrqQuiesce { address, value: 0 }),
        ] {
            node.push_resource(resource).expect("room");
        }
        node
    }

    #[test]
    fn a_device_on_the_line_stating_a_quiesce_in_its_own_window_may_share_it() {
        let shares = line_sharer(&sharer_on(126, SHARER_WINDOW + 0x38), 126);
        assert_eq!(
            shares,
            Some((
                SHARER,
                IrqQuiesce {
                    address: SHARER_WINDOW + 0x38,
                    value: 0
                }
            ))
        );
        assert_eq!(
            line_sharer(&sharer_on(127, SHARER_WINDOW + 0x38), 126),
            None,
            "another line"
        );
        assert_eq!(
            line_sharer(&sharer_on(126, 0xFE40_0038), 126),
            None,
            "a quiesce outside its own windows is another device's register"
        );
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
    fn a_mapped_sharer_is_silenced_by_writing_its_quiesce_in_its_window() {
        let candidate = line_sharer(&sharer_on(126, SHARER_WINDOW + 0x38), 126).unwrap();
        let registers = RegisterFile::new(SHARER_WINDOW, 0x100, 0xFFFF_FFFF);
        let sharers = map_sharers(&[candidate], &registers);
        assert_eq!(sharers.len(), 1);
        assert_eq!(sharers[0].node, SHARER);
        assert_eq!(
            registers.asked(),
            [(SHARER_WINDOW + 0x38, 4)],
            "its one register mapped, not its window"
        );
        sharers[0].quiesce.apply();
        assert_eq!(registers.word(0x38), 0, "the signal enables cleared");
        assert_eq!(registers.word(0x34), 0xFFFF_FFFF, "and nothing beside them");
        assert!(
            map_sharers(&[candidate], &NoRegisters).is_empty(),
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
