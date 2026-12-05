//! Device-reset surface of the Arch HAL (optional, `plans/GPU.md` GP9.4).
//!
//! A device whose reset turns off the translation unit inside it cannot have
//! that reset driven by its driver: cycling it would leave the device
//! reaching memory untranslated. The kernel holds such a reset, with the
//! bridges that carry the device's register and memory traffic. Only the
//! silicon is here; when to cycle it and what to restore after is the
//! kernel's, once for every port.
//!
//! A port with no such reset implements nothing.

use tairix_abi::HwNode;

/// A reset a port drives, as the port named it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ResetLine(u32);

impl ResetLine {
    /// The port's line `index`.
    #[must_use]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }
}

/// Why a reset refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResetError {
    /// The device did not acknowledge its bridge: its clock is not running.
    NoAnswer,
    /// Its memory traffic did not drain: its stop stays requested, so it
    /// begins no access, but what it began may yet complete.
    Undrained,
}

/// The resets a port holds for the kernel.
///
/// A line is in one of three states: *held* — in reset, its bridges stopped,
/// reaching nothing and reached by nothing — *released* — out of reset, its
/// registers reachable, its memory traffic stopped or, where a drain did not
/// complete, stopping — and *open*, reaching memory too. Every operation is
/// bounded and leaves the line in a state it names; only [`Self::hold`] and
/// a refused [`Self::release`] stop its register traffic.
pub trait DeviceReset: Sync {
    /// The line `provider`'s reset `reset` names, where the power domain
    /// `power` names, if any, is one this port holds with it.
    fn line(
        &self,
        provider: &HwNode,
        reset: u32,
        power: Option<(&HwNode, u32)>,
    ) -> Option<ResetLine>;

    /// Hold the device in reset with its bridges stopped, from any state.
    fn hold(&self, line: ResetLine);

    /// Take a held device out of reset with its registers reachable and its
    /// memory traffic stopped.
    ///
    /// # Errors
    ///
    /// [`ResetError::NoAnswer`] where its register bridge never acknowledges;
    /// the device is held again.
    fn release(&self, line: ResetLine) -> Result<(), ResetError>;

    /// Let a released device reach memory.
    ///
    /// # Errors
    ///
    /// [`ResetError::NoAnswer`] where its memory bridge never restarts, and
    /// [`ResetError::Undrained`] where it then does not stop again; the
    /// device stays released either way.
    fn open(&self, line: ResetLine) -> Result<(), ResetError>;

    /// Stop an open device reaching memory, returning once every access it
    /// began has completed; it is released afterwards.
    ///
    /// # Errors
    ///
    /// [`ResetError::Undrained`] where its traffic never drains; a later
    /// drain may yet complete it.
    fn drain(&self, line: ResetLine) -> Result<(), ResetError>;
}

/// The device-reset conformance vertical, driven per port against a model of
/// its device.
pub mod conformance {
    use super::{DeviceReset, HwNode, ResetError, ResetLine};

    /// What the model of a line's device shows.
    pub trait ResetProbe {
        /// Whether the device is in reset.
        fn in_reset(&self) -> bool;
        /// Whether a register access would reach it.
        fn registers_reachable(&self) -> bool;
        /// Whether an access it makes would reach memory.
        fn reaches_memory(&self) -> bool;
        /// Accesses it began that have not completed.
        fn outstanding(&self) -> u32;
        /// Begin an access that completes only once its bridge drains it.
        fn begin_access(&self);
        /// Run or stop its clock.
        fn clock(&self, running: bool);
        /// Make its traffic drain or never drain.
        fn stall(&self, stalled: bool);
        /// Make its memory bridge restart or never restart.
        fn jam(&self, jammed: bool);
    }

    fn assert_held(probe: &dyn ResetProbe, after: &str) {
        assert!(probe.in_reset(), "{after}: the device must be in reset");
        assert!(
            !probe.registers_reachable(),
            "{after}: a held device's registers must be unreachable"
        );
        assert!(
            !probe.reaches_memory(),
            "{after}: a held device must reach no memory"
        );
    }

    fn assert_released(probe: &dyn ResetProbe, after: &str) {
        assert!(
            !probe.in_reset(),
            "{after}: the device must be out of reset"
        );
        assert!(
            probe.registers_reachable(),
            "{after}: a released device's registers must stay reachable"
        );
        assert!(
            !probe.reaches_memory(),
            "{after}: a released device must begin no access"
        );
    }

    /// Run the suite on `line`, which `reset` named for the model `probe`
    /// shows, starting from any state with the device's clock running.
    ///
    /// # Panics
    ///
    /// Panics (failing the test) on any breach of the [`DeviceReset`]
    /// contract.
    pub fn run(reset: &dyn DeviceReset, line: ResetLine, probe: &dyn ResetProbe) {
        reset.hold(line);
        assert_held(probe, "hold");

        assert_eq!(reset.release(line), Ok(()), "a clocked device releases");
        assert_released(probe, "release, no memory before open");

        assert_eq!(reset.open(line), Ok(()), "a released device opens");
        assert!(probe.reaches_memory(), "open: memory reachable");

        probe.begin_access();
        assert_eq!(reset.drain(line), Ok(()), "a flowing device drains");
        assert_eq!(probe.outstanding(), 0, "drain: every access completed");
        assert_released(probe, "drain");

        probe.jam(true);
        assert_eq!(
            reset.open(line),
            Err(ResetError::NoAnswer),
            "a bridge that never restarts is refused"
        );
        assert_released(probe, "an unanswered open");
        probe.jam(false);

        assert_eq!(reset.open(line), Ok(()), "a drained device opens again");
        probe.stall(true);
        probe.begin_access();
        assert_eq!(
            reset.drain(line),
            Err(ResetError::Undrained),
            "traffic that never drains is refused"
        );
        assert_released(probe, "an undrained drain");
        assert_eq!(probe.outstanding(), 1, "what it began is not abandoned");
        assert_eq!(
            reset.open(line),
            Err(ResetError::Undrained),
            "an open whose stop never drains is refused"
        );
        assert_released(probe, "an undrained open");
        assert_eq!(probe.outstanding(), 1, "still not abandoned");
        probe.stall(false);
        assert_eq!(reset.drain(line), Ok(()), "a later drain completes it");
        assert_eq!(probe.outstanding(), 0);
        reset.hold(line);
        assert_held(probe, "hold of a drained device");

        probe.clock(false);
        assert_eq!(
            reset.release(line),
            Err(ResetError::NoAnswer),
            "a device with no clock refuses its release"
        );
        assert_held(probe, "an unanswered release");
        probe.clock(true);

        assert_eq!(reset.release(line), Ok(()), "a clock restored releases");
        assert_eq!(reset.open(line), Ok(()), "and opens");
        probe.clock(false);
        reset.hold(line);
        assert_held(probe, "hold of an open device whose clock stopped");
        probe.clock(true);
    }

    /// Check that `reset` names a line for `provider`'s reset `line_at` with
    /// its power domain `power_at`, and for nothing else: not another
    /// specifier, not a power domain elsewhere, not `other`.
    ///
    /// # Panics
    ///
    /// Panics (failing the test) on any breach of the [`DeviceReset`]
    /// contract.
    pub fn run_lines(
        reset: &dyn DeviceReset,
        provider: &HwNode,
        line_at: u32,
        power_at: u32,
        other: &HwNode,
    ) {
        assert!(
            reset
                .line(provider, line_at, Some((provider, power_at)))
                .is_some(),
            "the held reset and its power domain name a line"
        );
        assert!(
            reset.line(provider, line_at, None).is_some(),
            "a reset no power domain is stated for names a line"
        );
        assert_eq!(
            reset.line(provider, line_at, None),
            reset.line(provider, line_at, Some((provider, power_at))),
            "a reset names one line"
        );
        let refused = [
            (
                provider,
                line_at.wrapping_add(1),
                Some((provider, power_at)),
            ),
            (
                provider,
                line_at,
                Some((provider, power_at.wrapping_add(1))),
            ),
            (provider, line_at, Some((other, power_at))),
            (other, line_at, Some((other, power_at))),
            (other, line_at, None),
        ];
        for (at, specifier, power) in refused {
            assert!(
                reset.line(at, specifier, power).is_none(),
                "only the held reset with its own power domain names a line"
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::{DeviceReset, HwNode, ResetError, ResetLine};
        use super::{run, run_lines, ResetProbe};
        use std::sync::Mutex;
        use tairix_abi::{HwDeviceClass, HwResource};

        /// What a broken line gets wrong.
        #[derive(Copy, Clone, Eq, PartialEq)]
        enum Fault {
            None,
            OpensOnRelease,
            DrainsEarly,
            IgnoresClock,
            NamesAnyPowerDomain,
            HoldsOnFailedOpen,
            OpensUndrained,
        }

        #[derive(Copy, Clone, Eq, PartialEq)]
        enum Phase {
            Held,
            Released,
            Open,
        }

        struct State {
            phase: Phase,
            outstanding: u32,
            clocked: bool,
            stalled: bool,
            jammed: bool,
        }

        /// One line over an in-memory device, faithful unless told otherwise.
        struct Line {
            state: Mutex<State>,
            fault: Fault,
        }

        const LINE: ResetLine = ResetLine::new(7);
        const BLOCK: u64 = 0x1000;

        impl Line {
            fn new(fault: Fault) -> Self {
                Self {
                    state: Mutex::new(State {
                        phase: Phase::Held,
                        outstanding: 0,
                        clocked: true,
                        stalled: false,
                        jammed: false,
                    }),
                    fault,
                }
            }

            fn state(&self) -> std::sync::MutexGuard<'_, State> {
                self.state.lock().expect("line lock")
            }

            fn is_block(node: &HwNode) -> bool {
                node.resources()
                    .first()
                    .is_some_and(|window| window.base() == BLOCK)
            }
        }

        impl DeviceReset for Line {
            fn line(
                &self,
                provider: &HwNode,
                reset: u32,
                power: Option<(&HwNode, u32)>,
            ) -> Option<ResetLine> {
                let powered = power.is_none_or(|(domain, index)| {
                    self.fault == Fault::NamesAnyPowerDomain
                        || (Self::is_block(domain) && index == 1)
                });
                (Self::is_block(provider) && reset == 0 && powered).then_some(LINE)
            }

            fn hold(&self, _line: ResetLine) {
                self.state().phase = Phase::Held;
            }

            fn release(&self, _line: ResetLine) -> Result<(), ResetError> {
                let mut state = self.state();
                if !state.clocked && self.fault != Fault::IgnoresClock {
                    state.phase = Phase::Held;
                    return Err(ResetError::NoAnswer);
                }
                state.phase = if self.fault == Fault::OpensOnRelease {
                    Phase::Open
                } else {
                    Phase::Released
                };
                Ok(())
            }

            fn open(&self, _line: ResetLine) -> Result<(), ResetError> {
                let mut state = self.state();
                if state.jammed {
                    if self.fault == Fault::HoldsOnFailedOpen {
                        state.phase = Phase::Held;
                    }
                    return Err(ResetError::NoAnswer);
                }
                // A restart stops the traffic first, which a stall never lets
                // finish.
                if state.stalled && state.outstanding > 0 && self.fault != Fault::OpensUndrained {
                    return Err(ResetError::Undrained);
                }
                state.phase = Phase::Open;
                Ok(())
            }

            fn drain(&self, _line: ResetLine) -> Result<(), ResetError> {
                let mut state = self.state();
                state.phase = Phase::Released;
                if state.stalled {
                    return Err(ResetError::Undrained);
                }
                if self.fault != Fault::DrainsEarly {
                    state.outstanding = 0;
                }
                Ok(())
            }
        }

        impl ResetProbe for Line {
            fn in_reset(&self) -> bool {
                self.state().phase == Phase::Held
            }
            fn registers_reachable(&self) -> bool {
                self.state().phase != Phase::Held
            }
            fn reaches_memory(&self) -> bool {
                self.state().phase == Phase::Open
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

        fn node_at(base: u64) -> HwNode {
            let mut node = HwNode::new(1, 0, HwDeviceClass::Other);
            node.push_resource(HwResource::mmio(base, 0x100))
                .expect("room for a window");
            node
        }

        #[test]
        fn a_faithful_line_passes() {
            let line = Line::new(Fault::None);
            run(&line, LINE, &line);
            run_lines(&line, &node_at(BLOCK), 0, 1, &node_at(BLOCK + 0x100));
        }

        #[test]
        #[should_panic(expected = "no memory before open")]
        fn a_release_reaching_memory_is_caught() {
            let line = Line::new(Fault::OpensOnRelease);
            run(&line, LINE, &line);
        }

        #[test]
        #[should_panic(expected = "every access completed")]
        fn a_drain_returning_early_is_caught() {
            let line = Line::new(Fault::DrainsEarly);
            run(&line, LINE, &line);
        }

        #[test]
        #[should_panic(expected = "no clock refuses")]
        fn a_release_without_a_clock_is_caught() {
            let line = Line::new(Fault::IgnoresClock);
            run(&line, LINE, &line);
        }

        #[test]
        #[should_panic(expected = "an unanswered open: the device must be out of reset")]
        fn a_failed_open_that_holds_the_device_is_caught() {
            let line = Line::new(Fault::HoldsOnFailedOpen);
            run(&line, LINE, &line);
        }

        #[test]
        #[should_panic(expected = "an open whose stop never drains is refused")]
        fn an_open_past_traffic_that_never_drains_is_caught() {
            let line = Line::new(Fault::OpensUndrained);
            run(&line, LINE, &line);
        }

        #[test]
        #[should_panic(expected = "its own power domain")]
        fn a_power_domain_elsewhere_is_caught() {
            let line = Line::new(Fault::NamesAnyPowerDomain);
            run_lines(&line, &node_at(BLOCK), 0, 1, &node_at(BLOCK + 0x100));
        }
    }
}
