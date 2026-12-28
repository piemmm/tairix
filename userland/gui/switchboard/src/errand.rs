//! What the monitor has done for it off the loop that owes its window a
//! frame: a reading of the system, and what the desktop session is told or
//! asked.
//!
//! Each waits on another service, so the loop asks and adopts what lands
//! ([`Service::read`](crate::service::Service::read),
//! [`Service::told`](crate::service::Service::told)).

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::net_ipc::{NetInterfaceFactsRecord, NetInterfaceStateRecord};
use tairix_abi::switchboard_ipc::{MachineReport, NetworkReport, SwitchboardRequest, TraySummary};
use tairix_abi::Errno;

use crate::sample::{DegradedField, Sample};

/// The errands there are at once at most: one reading, one report of each
/// kind, and the last few presses the session has still to answer.
pub const ERRANDS_MOST: usize = 8;

/// One wait handed off.
#[derive(Clone, Debug)]
pub enum Errand {
    /// Read the system.
    Read(Ask),
    /// Tell the session.
    Tell(Report),
}

/// What an errand came to.
#[derive(Clone, Debug)]
pub enum Done {
    /// The system was read.
    Read(Reading),
    /// The session answered, or could not be asked.
    Told(Told, Result<(), Errno>),
}

/// What a reading is to take.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Ask {
    /// When it was asked for, on the monotonic clock.
    pub now_ns: u64,
    /// Every reading due, rather than the network interfaces alone.
    pub sample: bool,
    /// The interfaces moved, so what is held of them is read again.
    pub network_moved: bool,
}

/// What a reading took.
#[derive(Clone, Debug)]
pub struct Reading {
    /// The readings themselves.
    pub taken: Taken,
    /// The network report the interfaces make, where they were read again.
    pub network: Option<Box<NetworkReport>>,
}

/// The readings of one [`Ask`].
#[derive(Clone, Debug)]
pub enum Taken {
    /// Every reading due.
    Sample(Box<Sample>),
    /// The network interfaces alone, as last read.
    Network {
        /// Their fixed properties.
        facts: Option<Vec<NetInterfaceFactsRecord>>,
        /// Their link and addresses.
        state: Option<Vec<NetInterfaceStateRecord>>,
        /// What could not be read, each stated once.
        degradations: Vec<DegradedField>,
    },
}

/// What the desktop session is told, or asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Report {
    /// What the tray shows.
    Summary(TraySummary),
    /// What a watching screensaver draws.
    Machine(Box<MachineReport>),
    /// What the notification area says of the network.
    Network(Box<NetworkReport>),
    /// What the user asked of a task's window, which only the session can do,
    /// and what a refusal of it is stated as.
    Request(SwitchboardRequest, &'static str),
}

impl Report {
    /// Which report an answer to this one is about.
    #[must_use]
    pub const fn told(&self) -> Told {
        match self {
            Self::Summary(_) => Told::Summary,
            Self::Machine(_) => Told::Machine,
            Self::Network(_) => Told::Network,
            Self::Request(_, action) => Told::Request(action),
        }
    }
}

/// Which report an answer is to. One of each kind is unanswered at most, but
/// for requests, whose answers say what they are to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Told {
    /// The tray summary.
    Summary,
    /// The machine report.
    Machine,
    /// The network report.
    Network,
    /// The request a refusal of which is stated as this.
    Request(&'static str),
}
