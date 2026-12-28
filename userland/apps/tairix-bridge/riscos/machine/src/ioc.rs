//! IOC as tier 1 reads it: IRQ A's status and the control register's pins,
//! by the interrupts the session's guest has yet to take and by the frame
//! clock, with no printer, keyboard or drive at its lines; timer 1; and what
//! a program finds where the machine fits nothing on IOC's banks.
//!
//! Vertical flyback has no cycle to be timed in, so it lasts a stated span
//! of the program's own work after each frame, [`FLYBACK`].

use crate::boundary::{Kind, Register, Tier};
use crate::timer::Timer;

/// A read nothing answers: every line of the bus high, as the PRM has bit 1
/// pulled for software looking for an expansion card.
const UNDRIVEN: u32 = u32::MAX;
/// The data lines IOC's own registers drive.
const DRIVEN: u32 = 0xFF;

/// IRQ A's status bits that a session of tier 1's can have set.
mod status {
    /// The vertical sync.
    pub(super) const SYNC: u32 = 1 << 3;
    /// Timer 0, RISC OS's centisecond clock.
    pub(super) const TIMER_0: u32 = 1 << 5;
    /// Timer 1, which reloads whether or not anything asked it to, and
    /// which RISC OS never clears.
    pub(super) const TIMER_1: u32 = 1 << 6;
    /// The bit IOC holds set.
    pub(super) const FORCED: u32 = 1 << 7;
}

/// The control register's pins.
mod pin {
    /// The speaker's mute, low while the speaker sounds.
    pub(super) const MUTE: u32 = 1 << 5;
    /// High in the vertical flyback.
    pub(super) const FLYBACK: u32 = 1 << 7;
}

/// How long the flyback lasts, in instructions: the 45 lines of VGA's 525
/// that show nothing, 1.4 milliseconds, at an ARM3's twelve million a second.
const FLYBACK: u64 = 1 << 14;
/// The fewest instructions a poll of the pins takes: a load, a test and a
/// branch.
const POLL: u64 = 3;

/// `byte` on the lines IOC drives, the rest as nothing drives them.
const fn driven(byte: u32) -> u32 {
    UNDRIVEN & !DRIVEN | byte
}

/// The bus as a read of `register`, one of `timer`'s, finds it.
pub(crate) fn timer_read(timer: &Timer, register: Register) -> u32 {
    timer
        .read(register)
        .map_or(UNDRIVEN, |byte| driven(byte.into()))
}

/// IOC, and the banks nothing is fitted to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ioc {
    /// Timer 1.
    pub(crate) timer: Timer,
    /// The clock's interrupt waits for the guest to take it.
    tick: bool,
    /// And the vertical sync's.
    sync: bool,
    /// The work the session has done.
    work: u64,
    /// The work at which the flyback ends.
    flyback_ends: u64,
}

impl Ioc {
    pub(crate) const fn new() -> Self {
        Self {
            timer: Timer::new(),
            tick: false,
            sync: false,
            work: 0,
            flyback_ends: 0,
        }
    }

    /// A vertical sync, the session having done `work`: the flyback begins.
    pub(crate) const fn frame(&mut self, work: u64) {
        self.flyback_ends = work.saturating_add(FLYBACK);
    }

    /// The session as guest code begins to run: the `work` it has done, and
    /// whether its clock's and its vertical sync's interrupts wait.
    pub(crate) const fn follow(&mut self, work: u64, tick: bool, sync: bool) {
        self.work = work;
        self.tick = tick;
        self.sync = sync;
    }

    /// The bus as a read of `register` finds it, none where tier 1 models
    /// no read of it.
    pub(crate) fn read(&mut self, register: Register) -> Option<u32> {
        if register.tier(false) != Some(Tier::One) {
            return None;
        }
        if Timer::owns(register) {
            return Some(timer_read(&self.timer, register));
        }
        Some(match register.kind() {
            Kind::IocControl => driven(self.pins()),
            Kind::IocStatus => driven(self.status()),
            _ => UNDRIVEN,
        })
    }

    const fn status(&self) -> u32 {
        let mut status = status::TIMER_1 | status::FORCED;
        if self.sync {
            status |= status::SYNC;
        }
        if self.tick {
            status |= status::TIMER_0;
        }
        status
    }

    /// The pins: the I²C lines, the drive's ready line and the printer's
    /// acknowledge high at rest. A poll's work is done in reading them, so a
    /// program polling for the flyback's end meets it.
    const fn pins(&mut self) -> u32 {
        let mut pins = DRIVEN & !(pin::MUTE | pin::FLYBACK);
        if self.work < self.flyback_ends {
            pins |= pin::FLYBACK;
        }
        self.work = self.work.saturating_add(POLL);
        pins
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(ioc: &mut Ioc) -> u32 {
        ioc.read(Register::checked(Kind::IocControl, 0).unwrap())
            .unwrap()
    }

    fn status(ioc: &mut Ioc) -> u32 {
        ioc.read(Register::checked(Kind::IocStatus, 0).unwrap())
            .unwrap()
    }

    #[test]
    fn irq_a_s_status_is_what_the_guest_has_yet_to_take() {
        let mut ioc = Ioc::new();
        for (tick, sync, expected) in [
            (false, false, 0xFFFF_FFC0),
            (true, false, 0xFFFF_FFE0),
            (false, true, 0xFFFF_FFC8),
            (true, true, 0xFFFF_FFE8),
        ] {
            ioc.follow(0, tick, sync);
            assert_eq!(status(&mut ioc), expected, "{tick} {sync}");
        }
    }

    #[test]
    fn the_flyback_pin_is_high_for_a_while_after_a_frame() {
        let mut ioc = Ioc::new();
        ioc.follow(1000, false, false);
        assert_eq!(control(&mut ioc), 0xFFFF_FF5F, "low, every line at rest");
        ioc.frame(1000);
        assert_eq!(control(&mut ioc), 0xFFFF_FFDF, "high");
        ioc.follow(1000 + FLYBACK - 1, false, false);
        assert_eq!(control(&mut ioc), 0xFFFF_FFDF, "to its last instruction");
        ioc.follow(1000 + FLYBACK, false, false);
        assert_eq!(control(&mut ioc), 0xFFFF_FF5F, "over");
    }

    #[test]
    fn a_program_polling_for_the_end_of_the_flyback_meets_it_within_its_run() {
        let mut ioc = Ioc::new();
        ioc.frame(0);
        let polls = (0..FLYBACK)
            .take_while(|_| control(&mut ioc) & pin::FLYBACK != 0)
            .count();
        assert_eq!(polls as u64, FLYBACK.div_ceil(POLL));
    }

    #[test]
    fn a_register_tier_1_models_no_read_of_is_not_answered() {
        let mut ioc = Ioc::new();
        for (kind, number) in [
            (Kind::IocStatus, 1),
            (Kind::IocRequest, 0),
            (Kind::Bank, 1),
            (Kind::PrinterData, 0),
        ] {
            let register = Register::checked(kind, number).unwrap();
            assert_eq!(ioc.read(register), None, "{register:?}");
        }
    }
}
