//! The session's processors: one per profile, made when first needed, the
//! register file and the FPA handed across at each switch, as one register
//! file serves both on a processor with both programmer's models.

use tairix_riscos_arm::cpu::debug::{DebugUnit, Thread};
use tairix_riscos_arm::cpu::{BadState, Context, Cpu, State};
use tairix_riscos_arm::profile::{Profile, BIT32};

use crate::memory::Bits;

/// The processors a session keeps: one per profile.
pub(crate) const PROFILES: usize = 2;

/// A context's processors while another context's run: the profile it was
/// running under, each processor's context, and what the debug unit kept
/// for its code. A processor it never had is at reset when it next runs.
pub(crate) struct Parked {
    current: Bits,
    cpus: [Option<Context>; PROFILES],
    debug: Thread,
}

impl Parked {
    /// A new context's: every processor at reset, `bits` current.
    pub(crate) const fn fresh(bits: Bits) -> Self {
        Self {
            current: bits,
            cpus: [const { None }; PROFILES],
            debug: Thread::RUNNING,
        }
    }

    /// The stepping a debugger set for this context's code let go.
    pub(crate) const fn release_debug(&mut self) {
        self.debug = self.debug.released();
    }
}

const fn index(bits: Bits) -> usize {
    match bits {
        Bits::Bit26 => 0,
        Bits::Bit32 => 1,
    }
}

/// The processor code runs on, by the profile it was loaded under.
pub(crate) struct Processor {
    cpus: [Option<Cpu>; PROFILES],
    current: Bits,
    /// What 26-bit code runs on.
    classic: &'static Profile,
    /// Decoded pages each processor keeps.
    memo_pages: usize,
    irq: bool,
}

impl Processor {
    /// A processor of `bits` at reset, keeping `memo_pages` decoded pages,
    /// 26-bit code's being `classic`.
    pub(crate) fn new(bits: Bits, classic: &'static Profile, memo_pages: usize) -> Self {
        let mut processor = Self {
            cpus: [const { None }; PROFILES],
            current: bits,
            classic,
            memo_pages,
            irq: false,
        };
        processor.of(bits);
        processor
    }

    /// The profile current.
    pub(crate) const fn bits(&self) -> Bits {
        self.current
    }

    /// The current processor.
    pub(crate) fn cpu(&mut self) -> &mut Cpu {
        self.of(self.current)
    }

    /// The 32-bit profile's processor, made if it has not yet run: the only
    /// one with VFP and Advanced SIMD, whose unit VFPSupport keeps whichever
    /// profile is running.
    pub(crate) fn with_vfp(&mut self) -> &mut Cpu {
        self.of(Bits::Bit32)
    }

    /// The processor of `bits`, made if it has not yet run.
    fn of(&mut self, bits: Bits) -> &mut Cpu {
        let (classic, memo_pages) = (self.classic, self.memo_pages);
        self.cpus[index(bits)].get_or_insert_with(|| {
            let profile = match bits {
                Bits::Bit26 => classic,
                Bits::Bit32 => &BIT32,
            };
            Cpu::new(profile, memo_pages)
        })
    }

    /// The current processor's registers.
    pub(crate) fn state(&mut self) -> State {
        self.cpu().state()
    }

    /// Makes the processor of `bits` current with `state`; refused, and
    /// nothing changed, if `state` names a mode that profile lacks.
    pub(crate) fn load(&mut self, bits: Bits, state: &State) -> Result<(), BadState> {
        if bits == self.current {
            return self.cpu().set_state(state);
        }
        let (fpa, fpa_active) = (*self.cpu().fpa(), self.cpu().fpa_active());
        let irq = self.irq;
        let cpu = self.of(bits);
        cpu.set_state(state)?;
        *cpu.fpa_mut() = fpa;
        cpu.set_fpa_active(fpa_active);
        cpu.clear_exclusive();
        cpu.set_irq(irq);
        if let Some(previous) = self.cpus[index(self.current)].as_mut() {
            previous.set_irq(false);
        }
        let from = core::mem::replace(&mut self.current, bits);
        self.carry_debug(from);
        Ok(())
    }

    /// The debug unit handed from the processor of `from` to the current
    /// one, as the register file is: the two are one processor's two
    /// programmer's models, so what a debugger set stops either.
    fn carry_debug(&mut self, from: Bits) {
        if from == self.current {
            return;
        }
        if let Some(unit) = self.cpus[index(from)].as_mut().and_then(Cpu::detach_debug) {
            self.cpu().put_debug(unit);
        }
    }

    /// The processors' contexts, set aside for another context's, with what
    /// the debug unit kept for the code they ran.
    pub(crate) fn park(&mut self) -> Parked {
        let debug = self
            .cpu()
            .debug_mut()
            .map_or(Thread::RUNNING, DebugUnit::park);
        Parked {
            current: self.current,
            cpus: [&self.cpus[0], &self.cpus[1]].map(|cpu| cpu.as_ref().map(Cpu::context)),
            debug,
        }
    }

    /// `parked` made the processors' contexts, the interrupt line moved to
    /// its current processor as it stands. A parked context holds only what
    /// these processors gave, so neither is refused but by a kernel fault,
    /// which leaves them part changed.
    pub(crate) fn resume(&mut self, parked: &Parked) -> Result<(), BadState> {
        let irq = self.irq;
        for bits in [Bits::Bit26, Bits::Bit32] {
            let kept = parked.cpus[index(bits)];
            if kept.is_none() && self.cpus[index(bits)].is_none() && bits != parked.current {
                continue;
            }
            let cpu = self.of(bits);
            let context = match kept {
                Some(context) => context,
                None => cpu.reset_context(),
            };
            cpu.resume(&context)?;
            cpu.set_irq(irq && bits == parked.current);
        }
        let from = core::mem::replace(&mut self.current, parked.current);
        self.carry_debug(from);
        if let Some(unit) = self.cpu().debug_mut() {
            unit.unpark(parked.debug);
        }
        Ok(())
    }

    /// Whether the kernel's interrupt line is asserted.
    pub(crate) const fn irq(&self) -> bool {
        self.irq
    }

    /// Asserts or releases the interrupt line the kernel's timed work drives.
    pub(crate) fn set_irq(&mut self, asserted: bool) {
        self.irq = asserted;
        self.cpu().set_irq(asserted);
    }
}
