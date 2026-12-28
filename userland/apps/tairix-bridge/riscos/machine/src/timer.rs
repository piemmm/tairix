//! IOC's timer 1, the one RISC OS leaves to programs, on the session's
//! clock: a sixteen-bit count going down at 2 MHz, loaded from its latch by
//! the go command and on the tick after it reaches nought, so it goes round
//! in one tick more than the latch holds; and read as the latch command last
//! copied it out. IOMD keeps the same timer at the same addresses.
//!
//! The chips answer within a run of guest code, where the time is not known,
//! so an access that turns on it stops the processor, which makes it again
//! once the session has told the timer the moment it is.

use tairix_riscos_kernel::clock::{Moment, SECOND_NS};

use crate::boundary::{Kind, Register};

/// How often it counts, in hertz.
const RATE_HZ: u64 = 2_000_000;
/// The nanoseconds of one of its ticks.
const TICK_NS: u64 = SECOND_NS / RATE_HZ;

/// The timer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timer {
    /// What it is loaded with.
    latch: u16,
    /// Its count at `at`, a tick of its own.
    count: u16,
    at: Moment,
    /// Its count as last copied out.
    copied: u16,
    /// The moment it is, for the access that asked.
    now: Option<Moment>,
    /// An access stopped for the moment.
    asks: bool,
}

/// The timer could not do what a write asks before it knows the moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct AsksMoment;

impl Timer {
    pub(crate) const fn new() -> Self {
        Self {
            latch: u16::MAX,
            count: u16::MAX,
            at: Moment::START,
            copied: u16::MAX,
            now: None,
            asks: false,
        }
    }

    /// Whether `register` is one of its own.
    pub(crate) const fn owns(register: Register) -> bool {
        register.number() == 1
            && matches!(
                register.kind(),
                Kind::TimerLow | Kind::TimerHigh | Kind::TimerGo | Kind::TimerLatch
            )
    }

    /// Whether an access stopped for the moment, to be made again once
    /// [`Self::learn`] has told it.
    pub(crate) const fn asks(&self) -> bool {
        self.asks
    }

    /// The moment it is as guest code begins to run, given where an access
    /// asked it: known to that run alone.
    pub(crate) const fn learn(&mut self, now: Option<Moment>) {
        self.now = now;
        self.asks = false;
    }

    /// The byte a read of `register` finds, none for a command's.
    pub(crate) const fn read(&self, register: Register) -> Option<u8> {
        let [low, high] = self.copied.to_le_bytes();
        match register.kind() {
            Kind::TimerLow => Some(low),
            Kind::TimerHigh => Some(high),
            _ => None,
        }
    }

    /// `register` written with `byte`.
    ///
    /// # Errors
    ///
    /// [`AsksMoment`], nothing done, for the write to be made again.
    pub(crate) fn write(&mut self, register: Register, byte: u8) -> Result<(), AsksMoment> {
        let Some(now) = self.now.take() else {
            self.asks = true;
            return Err(AsksMoment);
        };
        self.count_to(now);
        let [low, high] = self.latch.to_le_bytes();
        match register.kind() {
            Kind::TimerLow => self.latch = u16::from_le_bytes([byte, high]),
            Kind::TimerHigh => self.latch = u16::from_le_bytes([low, byte]),
            Kind::TimerGo => {
                self.count = self.latch;
                self.at = now;
            }
            _ => self.copied = self.count,
        }
        Ok(())
    }

    /// Its count brought to `now`.
    fn count_to(&mut self, now: Moment) {
        let ticks = now.nanos().saturating_sub(self.at.nanos()) / TICK_NS;
        self.at = Moment::from_nanos(self.at.nanos() + ticks * TICK_NS);
        let to_nought = u64::from(self.count);
        let left = if ticks <= to_nought {
            to_nought - ticks
        } else {
            let round = u64::from(self.latch) + 1;
            u64::from(self.latch) - (ticks - to_nought - 1) % round
        };
        // It is no more than the count or the latch it came of.
        self.count = u16::try_from(left).unwrap_or(u16::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOW: Kind = Kind::TimerLow;
    const HIGH: Kind = Kind::TimerHigh;
    const GO: Kind = Kind::TimerGo;
    const LATCH: Kind = Kind::TimerLatch;

    /// `ticks` of the timer's, and `nanos` past them.
    fn at(ticks: u64, nanos: u64) -> Moment {
        Moment::from_nanos(ticks * TICK_NS + nanos)
    }

    fn write(timer: &mut Timer, kind: Kind, byte: u8, now: Moment) {
        let register = Register::checked(kind, 1).unwrap();
        assert_eq!(timer.write(register, byte), Err(AsksMoment), "no moment");
        assert!(timer.asks());
        timer.learn(Some(now));
        assert!(!timer.asks());
        assert_eq!(timer.write(register, byte), Ok(()));
    }

    /// Its count at `now`, copied out and read as a program reads it.
    fn count(timer: &mut Timer, now: Moment) -> u16 {
        write(timer, LATCH, 0, now);
        let byte = |kind| timer.read(Register::checked(kind, 1).unwrap()).unwrap();
        u16::from_le_bytes([byte(LOW), byte(HIGH)])
    }

    /// A timer set going from `latch` at `now`.
    fn going(latch: u16, now: Moment) -> Timer {
        let mut timer = Timer::new();
        let [low, high] = latch.to_le_bytes();
        write(&mut timer, HIGH, high, now);
        write(&mut timer, LOW, low, now);
        write(&mut timer, GO, 0xA5, now);
        timer
    }

    #[test]
    fn it_counts_down_at_two_megahertz_from_what_it_is_loaded_with() {
        let mut timer = going(0x3200, at(40, 123));
        assert_eq!(count(&mut timer, at(40, 123)), 0x3200);
        assert_eq!(count(&mut timer, at(41, 122)), 0x3200, "not yet a tick");
        assert_eq!(count(&mut timer, at(41, 123)), 0x31FF);
        assert_eq!(count(&mut timer, at(40 + 0x3200, 123)), 0, "nought");
        // A millisecond is two thousand ticks.
        let mut timer = going(0xFFFF, Moment::START);
        let millisecond = Moment::from_nanos(1_000_000);
        assert_eq!(count(&mut timer, millisecond), 0xFFFF - 2000);
    }

    #[test]
    fn it_goes_round_in_a_tick_more_than_its_latch_holds() {
        for latch in [0u16, 1, 9, 0x4E1F, u16::MAX] {
            let round = u64::from(latch) + 1;
            let mut timer = going(latch, at(0, 0));
            for (turns, into) in [(1, 0), (1, 1), (3, round / 2), (1000, 0), (1000, round - 1)] {
                let left = u64::from(latch) - into % round;
                assert_eq!(
                    u64::from(count(&mut timer, at(turns * round + into, 0))),
                    left,
                    "latch {latch}, {into} ticks into round {turns}"
                );
                timer = going(latch, at(0, 0));
            }
        }
    }

    /// A count read again and again loses nothing to the parts of a tick
    /// each reading falls in.
    #[test]
    fn however_often_it_is_read_it_keeps_the_time() {
        let mut often = going(999, at(0, 0));
        for nanos in (0..5_000_000).step_by(333) {
            let now = Moment::from_nanos(nanos);
            let mut once = going(999, at(0, 0));
            assert_eq!(count(&mut often, now), count(&mut once, now), "{nanos} ns");
        }
    }

    #[test]
    fn a_new_latch_is_loaded_only_as_the_count_runs_out_or_by_the_go_command() {
        let mut timer = going(100, at(0, 0));
        write(&mut timer, LOW, 10, at(50, 0));
        assert_eq!(count(&mut timer, at(60, 0)), 40, "counting on");
        assert_eq!(count(&mut timer, at(100, 0)), 0);
        assert_eq!(count(&mut timer, at(101, 0)), 10, "the new latch's");
        assert_eq!(count(&mut timer, at(112, 0)), 10, "and its round");
        write(&mut timer, LOW, 200, at(113, 0));
        write(&mut timer, GO, 0, at(113, 0));
        assert_eq!(count(&mut timer, at(114, 0)), 199);
    }

    #[test]
    fn a_read_finds_what_was_last_copied_out_and_a_command_reads_as_nothing() {
        let mut timer = going(0x1234, at(0, 0));
        assert_eq!(count(&mut timer, at(0x34, 0)), 0x1200);
        let byte = |timer: &Timer, kind| timer.read(Register::checked(kind, 1).unwrap());
        write(&mut timer, GO, 0, at(0x100, 0));
        assert_eq!(byte(&timer, HIGH), Some(0x12), "until it is copied again");
        assert_eq!(byte(&timer, LOW), Some(0));
        assert_eq!(byte(&timer, GO), None);
        assert_eq!(byte(&timer, LATCH), None);
    }

    /// The moment is the access's that asked it, never kept for a later one.
    #[test]
    fn the_moment_is_known_to_the_run_that_asked_it_alone() {
        let mut timer = going(10, at(0, 0));
        let latch = Register::checked(LATCH, 1).unwrap();
        assert_eq!(timer.write(latch, 0), Err(AsksMoment));
        timer.learn(Some(at(3, 0)));
        // An interrupt ran first, and the run ended before the access.
        timer.learn(None);
        assert_eq!(timer.write(latch, 0), Err(AsksMoment), "asked afresh");
    }

    #[test]
    fn a_clock_that_seems_to_go_back_changes_nothing() {
        let mut timer = going(500, at(1000, 0));
        assert_eq!(count(&mut timer, at(900, 0)), 500);
        assert_eq!(count(&mut timer, at(1100, 0)), 400);
        assert!(count(&mut timer, Moment::from_nanos(u64::MAX)) <= 500);
    }
}
