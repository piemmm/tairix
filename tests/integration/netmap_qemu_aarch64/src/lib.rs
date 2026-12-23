//! The network-map vertical's shared contract (`plans/NETMAP.md` `NM2c`).
//!
//! The freestanding guest kernel (`src/main.rs`) and the host runner's
//! enrolment (`tools/xtask/src/commands/qemu_tests.rs`) both read these
//! definitions, so the gesture the host injects and the witness the guest
//! latches can never drift apart.
//!
//! # What the vertical proves that no host test can
//!
//! Every piece of the map is host-tested: the model and its bounds, the ingest
//! that projects interfaces, subnets, routers and the gateway into it, the
//! passive inference, the layout, the viewport and the renderer. What only a
//! running machine can show is that they are wired to the live system — that
//! `netmap`, launched from the desktop's program library, reads the real
//! interface state, neighbour cache and routing table through the capability-
//! checked System Information API of a booted machine whose one NIC has
//! autoconfigured against a router-advertising peer, and draws its interface,
//! subnet and gateway tiers on screen; that its prober reaches a real host;
//! and that the posture chosen just before *Quit* is the one the next launch
//! probes at.
//!
//! # Who states what
//!
//! - The **host** reads the serial transcript, so it gates its gestures and its
//!   screendump on the desktop session's own announcements: the desktop
//!   revealed, the library shown, the map's window on screen, and — the honest
//!   "the map has real data drawn, not an empty first frame" signal — the
//!   window on screen wearing the title it takes once its first read lands
//!   (`WINDOW_RETITLED`).
//! - The **guest** judges the kernel's audit stream, which no process writes, so it
//!   gates on those: the bundle a load names and the map's own exit. What the
//!   desktop and the map themselves record reaches the log stream alone, so the
//!   window shown and the prober's records are latched there.
//!
//! Neither side infers the other's facts, and neither counts a cumulative
//! event an unrelated subsystem's cadence could shift under it
//! (`plans/OPEN-DEFECTS.md` D19/D20).
//!
//! # Why the guest cannot exit early
//!
//! The run passes on the second launch's first pass, and that launch is the
//! script's final gesture, sent only after the runner has read the screendump
//! back. A map that failed before then exits with no pass finished, which fails
//! the run at once.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_abi::{SyscallNumber, SYSCALLS};

/// Bare name of the network-map application the library row launches — the
/// bundle is `<system application store>/<name>.app`, composed from the shared
/// `lib/abi` spellings on both sides rather than written out here.
pub const NETMAP_APP_NAME: &str = "netmap";

/// Process name (`comm`) the kernel attests for the launched map — the
/// principal whose clean exit (the user's *Quit*) ends the run.
pub const NETMAP_COMM: &str = NETMAP_APP_NAME;

/// The posture the script chooses in the map's settings window just before it
/// quits the map, as the map's records spell it: any but the one a store with
/// nothing in it gives. The script reads it as one of the map's own postures,
/// so a spelling the map does not have fails the enrolment.
pub const CHOSEN_POSTURE: &str = "thorough";

/// Name of the syscall a process ends through, as the audit `sc` field renders
/// it. Read from the `abi-v1` table so a rename moves the witness with it
/// instead of leaving a string here that matches nothing and times out. The
/// table is dense, so a number's row is its index.
pub const EXIT_SYSCALL: &str = SYSCALLS[SyscallNumber::EXIT.as_u16() as usize].name;

#[cfg(test)]
mod tests {
    use super::EXIT_SYSCALL;
    use tairix_abi::{spec_for, SyscallNumber};

    /// The exit witness is the name the dispatcher's own lookup audits, so a
    /// renamed syscall fails this test rather than silently leaving the
    /// guest's gate unmatchable and the run reported as a timeout.
    #[test]
    fn the_exit_witness_names_the_syscall_the_dispatcher_audits() {
        assert_eq!(
            Some(EXIT_SYSCALL),
            spec_for(SyscallNumber::EXIT).map(|spec| spec.name)
        );
    }
}
