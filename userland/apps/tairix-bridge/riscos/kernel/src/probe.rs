//! The breakpoints the processor's debug unit holds for the session: the
//! Debugger module's, which RISC OS code sets, and the session's debugger's
//! ([`session`]). The unit is on the processor only while one is set or the
//! session's debugger is attached, so a session nobody debugs pays nothing
//! for it.

pub mod session;

use alloc::vec::Vec;

use tairix_riscos_arm::cpu::debug::{DebugUnit, Halt, Stepping};
use tairix_riscos_arm::mmu::Space;

use crate::memory::layout::APPLICATION;
use crate::os::{Fail, Os, Unwind};

/// The most breakpoints the Debugger module holds, as Debugger 2.08 does.
pub const GUEST_MOST: usize = 16;

/// A breakpoint the Debugger module set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct GuestBreakpoint {
    pub(crate) address: u32,
    /// The space of the task that set it, where the address lies in
    /// application space and each task has its own memory there.
    space: Option<Space>,
}

impl GuestBreakpoint {
    /// The space of the task that set it, where it lies in application
    /// space.
    pub(crate) const fn space(&self) -> Option<Space> {
        self.space
    }
}

/// Why a breakpoint could not be set or cleared.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refused {
    /// [`GUEST_MOST`] are set.
    Full,
    /// None is set there.
    NotSet,
}

/// The session's breakpoints.
pub(crate) struct Probe {
    /// The Debugger module's, in the order set.
    guest: Vec<GuestBreakpoint>,
    /// The session's debugger's probe, while attached.
    session: Option<session::Probe>,
}

impl Probe {
    pub(crate) const fn new() -> Self {
        Self {
            guest: Vec::new(),
            session: None,
        }
    }

    /// The Debugger module's breakpoints, in the order set.
    pub(crate) fn guest(&self) -> &[GuestBreakpoint] {
        &self.guest
    }

    /// The Debugger module's breakpoint at `address` seen from `space`.
    fn guest_at(&self, address: u32, space: Space) -> Option<usize> {
        self.guest
            .iter()
            .position(|set| set.address == address && set.space.is_none_or(|own| own == space))
    }
}

impl Os<'_> {
    /// The space a breakpoint at `address` belongs to: the current task's in
    /// application space, none elsewhere.
    fn breakpoint_space(&self, address: u32) -> Option<Space> {
        (APPLICATION..self.application_ceiling())
            .contains(&address)
            .then(|| self.memory.current_space())
    }

    /// Sets the Debugger module's breakpoint at `address`; one already there
    /// stays as it is.
    pub(crate) fn set_guest_breakpoint(
        &mut self,
        address: u32,
    ) -> Result<Result<(), Refused>, Fail> {
        let space = self.breakpoint_space(address);
        let set = GuestBreakpoint { address, space };
        let guest = &mut self.world.probe.guest;
        if guest.contains(&set) {
            return Ok(Ok(()));
        }
        if guest.len() == GUEST_MOST {
            return Ok(Err(Refused::Full));
        }
        guest.try_reserve(1).map_err(|_| self.no_memory())?;
        self.world.probe.guest.push(set);
        let synced = self.sync_probe();
        if synced.is_err() {
            self.world.probe.guest.pop();
        }
        synced.map(Ok)
    }

    /// Whether the Debugger module has a breakpoint at `address` that the
    /// current task would stop at.
    pub(crate) fn guest_breaks_at(&self, address: u32) -> bool {
        let space = self.memory.current_space();
        self.world.probe.guest_at(address, space).is_some()
    }

    /// Clears the Debugger module's breakpoint at `address`: the current
    /// task's, else another task's, which `*BreakList` shows too.
    pub(crate) fn clear_guest_breakpoint(
        &mut self,
        address: u32,
    ) -> Result<Result<(), Refused>, Fail> {
        let space = self.memory.current_space();
        let probe = &self.world.probe;
        let place = probe
            .guest_at(address, space)
            .or_else(|| probe.guest.iter().position(|set| set.address == address));
        let Some(place) = place else {
            return Ok(Err(Refused::NotSet));
        };
        let cleared = self.world.probe.guest.remove(place);
        let synced = self.sync_probe();
        if synced.is_err() {
            // The room it left is still held.
            self.world.probe.guest.insert(place, cleared);
        }
        synced.map(Ok)
    }

    /// Clears every breakpoint the Debugger module set.
    pub(crate) fn clear_guest_breakpoints(&mut self) -> Result<(), Fail> {
        let cleared = core::mem::take(&mut self.world.probe.guest);
        let synced = self.sync_probe();
        if synced.is_err() {
            self.world.probe.guest = cleared;
        }
        synced
    }

    /// The processor's debug unit made to hold the breakpoints set: on while
    /// one is, off otherwise. Where the host has no room for them, nothing
    /// changes.
    fn sync_probe(&mut self) -> Result<(), Fail> {
        let probe = &self.world.probe;
        let host = probe.session.as_ref();
        let mut addresses = Vec::new();
        let mut watches = Vec::new();
        let room = probe.guest.len() + session::MOST_BREAKPOINTS;
        if addresses.try_reserve_exact(room).is_err()
            || watches
                .try_reserve_exact(session::MOST_BREAKPOINTS)
                .is_err()
        {
            return Err(self.no_memory());
        }
        addresses.extend(probe.guest.iter().map(|set| set.address));
        if let Some(host) = host {
            addresses.extend(host.code());
            watches.extend(host.watches());
        }
        let attached = host.is_some();
        self.memory.set_debug_watches(watches);
        let cpu = self.world.processor.cpu();
        if addresses.is_empty() && !attached {
            cpu.detach_debug();
        } else {
            cpu.attach_debug().set_breakpoints(addresses);
        }
        Ok(())
    }

    /// The debug unit stopped the run: the session's debugger's stop first,
    /// then a breakpoint of the Debugger module's where the program arrives
    /// at one, whatever stopped it there, which stops the program at its
    /// prompt unless the session's debugger steps on; one set in another
    /// task's memory is passed. A step under way goes on unless the
    /// session's debugger sends the session on afresh.
    pub(crate) fn halted(&mut self, halt: Halt) -> Result<(), Unwind> {
        let cpu = self.world.processor.cpu();
        let pc = cpu.pc();
        let arrived = cpu.debug().is_some_and(|unit| !unit.passing());
        let space = self.memory.current_space();
        let guest = arrived && self.world.probe.guest_at(pc, space).is_some();
        let go = self.session_halted(halt, pc)?;
        if guest && go.is_none_or(|go| go == session::Go::Continue) {
            crate::debugger::reached(self, pc)?;
        }
        let stepping = match go {
            Some(go) => self.stepping_for(go),
            None => self
                .world
                .processor
                .cpu()
                .debug()
                .map_or(Stepping::Run, DebugUnit::stepping),
        };
        // Passed once only where the program goes on from the same place.
        if let Some(unit) = self.world.processor.cpu().debug_mut() {
            unit.resume(pc, stepping);
        }
        Ok(())
    }
}
