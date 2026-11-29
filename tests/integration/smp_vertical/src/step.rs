//! Where an SMP vertical can fail.

use tairix_itest_finisher::FailurePoint;

tairix_itest_finisher::failure_table! {
    /// Why an SMP vertical failed.
    pub enum Step {
        /// The board's description could not be read.
        Board = 1 => "the board's description could not be read",
        /// The board gave no counter frequency.
        Clock = 2 => "the board gave no counter frequency",
        /// The interrupt controller was not discovered or would not come up.
        Interrupts = 3 => "the interrupt controller was not discovered or would not come up",
        /// The board declared no secondary start mechanism this kernel uses.
        Conduit = 4 => "the board declared no secondary start mechanism this kernel uses",
        /// The boot CPU is not one the board declares.
        BootCpu = 5 => "the boot CPU is not one the board declares",
        /// The board declares fewer than two CPUs, or more than the run holds.
        Topology = 6 => "the board declares fewer than two CPUs, more than the run holds, or another count than the run takes",
        /// Per-CPU storage could not be registered.
        Storage = 7 => "per-CPU storage could not be registered",
        /// The arch handle refused the board's CPUs.
        Arch = 8 => "the arch handle refused the board's CPUs",
        /// The secondary entry could not be installed.
        Entry = 9 => "the secondary entry could not be installed",
        /// A secondary's trap path did not come up.
        Join = 10 => "a secondary's trap path did not come up",
        /// A CPU lies past what xAPIC names on a CPU without x2APIC.
        X2apic = 11 => "a CPU lies past what xAPIC names on a CPU without x2APIC",
        /// A secondary could not be started.
        Start = 12 => "a secondary CPU could not be started",
        /// A secondary's entry ran on a CPU other than the one started.
        WrongCpu = 13 => "a secondary's entry ran on a CPU other than the one started",
        /// An IPI landed on a CPU it was not raised at.
        WrongTarget = 14 => "an IPI landed on a CPU it was not raised at",
        /// A CPU does not hold PAN on a model offering it.
        Pan = 15 => "a CPU does not hold PAN on a model offering it",
        /// With translation off, the stack-link probe refused the CPU's own stack.
        StackProbe = 16 => "with translation off, the stack-link probe refused the CPU's own stack",
        /// The firmware refused a remote fence to a live hart.
        Fence = 17 => "the firmware refused a remote fence to a live hart",
        /// The AP has an id xAPIC names on a run that needs one past it.
        Layout = 18 => "the AP has an id xAPIC names on a run that needs one past it",
        /// The boot CPU does not hold SMAP.
        BootSmap = 19 => "the boot CPU does not hold SMAP",
        /// The AP lacking SMAP was not refused for it and dropped.
        NotRefused = 20 => "the AP lacking SMAP was not refused for it and dropped from the map",
        /// An AP refused for a protection it lacks ran the kernel's entry.
        RefusedRan = 21 => "an AP refused for a protection it lacks ran the kernel's entry",
        /// The arch handle could not be published to the secondaries.
        Unpublished = 22 => "the arch handle could not be published to the secondaries",
    }
}

/// Why a board, or a secondary joining it, did not come up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The board's description could not be read.
    Board,
    /// The board gave no counter frequency.
    Clock,
    /// The interrupt controller was not discovered or would not come up.
    Interrupts,
    /// The board declared no secondary start mechanism this kernel uses.
    Conduit,
    /// The boot CPU is not one the board declares.
    BootCpu,
    /// The board declares fewer than two CPUs, or more than the run holds.
    Topology,
    /// Per-CPU storage could not be registered.
    Storage,
    /// The arch handle refused the board's CPUs.
    Arch,
    /// The secondary entry could not be installed.
    Entry,
    /// A secondary's trap path did not come up.
    Join,
    /// A CPU lies past what xAPIC names on a CPU without x2APIC.
    X2apic,
}

impl Refusal {
    /// What went wrong, for a transcript.
    #[must_use]
    pub fn describe(self) -> &'static str {
        Step::from(self).describe()
    }
}

impl From<Refusal> for Step {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Board => Self::Board,
            Refusal::Clock => Self::Clock,
            Refusal::Interrupts => Self::Interrupts,
            Refusal::Conduit => Self::Conduit,
            Refusal::BootCpu => Self::BootCpu,
            Refusal::Topology => Self::Topology,
            Refusal::Storage => Self::Storage,
            Refusal::Arch => Self::Arch,
            Refusal::Entry => Self::Entry,
            Refusal::Join => Self::Join,
            Refusal::X2apic => Self::X2apic,
        }
    }
}
