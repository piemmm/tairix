//! One radio as the service drives it: its hand-off, the facts and the
//! attachment that come before its engine, the one call it has in flight,
//! and the credential of a join not remembered.

use alloc::boxed::Box;

use tairix_abi::driver::wlan_channel::DeviceInfo;
use tairix_abi::wlan::{
    AskedJoin, BandSet, IfName, JoinFailure, JoinOutcome, WlanInterfaceRecord, WlanState,
    WlanStatus,
};
use tairix_wlan::profile::Profile;
use tairix_wlan::sme::{Purpose, Station};
use tairix_wlan::MacAddress;

/// Where a radio stands.
pub(crate) enum Stage {
    /// Its facts are asked for.
    Probing,
    /// It is being attached, its facts in hand.
    Attaching(Box<DeviceInfo>),
    /// Its engine drives it.
    Serving(Box<Station>),
    /// Its driver refused it or stopped answering; it waits for the device
    /// manager to hand over the channel of a driver that restarted.
    Lost,
}

/// What the call in flight is for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Pending {
    /// The radio's facts.
    Info,
    /// The attachment.
    Attach,
    /// An engine call.
    Engine(Purpose),
}

/// The call a radio has in flight: one at a time, so its replies come back
/// in the order the engine asked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct InFlight {
    pub ticket: u64,
    pub pending: Pending,
}

/// The credential of a join to a network not remembered, or remembered with
/// another: kept while the engine joins that network, or until a join that
/// saves it connects.
pub(crate) struct Adhoc {
    pub join: u32,
    pub profile: Profile,
    pub save: bool,
}

/// A radio handed to the service.
pub(crate) struct Radio {
    pub iface: IfName,
    pub channel: u32,
    pub endpoint: u64,
    pub slot: u8,
    pub port: u64,
    pub stage: Stage,
    pub call: Option<InFlight>,
    pub adhoc: Option<Adhoc>,
}

impl Radio {
    /// Let a credential joined with once go when its engine no longer joins
    /// that network: a roam or a rejoin within the link still needs it.
    pub fn settle_adhoc(&mut self) {
        let joining = self.station().and_then(Station::network);
        if self
            .adhoc
            .as_ref()
            .is_some_and(|adhoc| joining != Some(adhoc.profile.network()))
        {
            self.adhoc = None;
        }
    }

    /// Whether its driver refused it or is gone.
    pub const fn is_lost(&self) -> bool {
        matches!(self.stage, Stage::Lost)
    }

    /// Its engine, while it serves.
    pub fn station(&self) -> Option<&Station> {
        match &self.stage {
            Stage::Serving(station) => Some(station),
            _ => None,
        }
    }

    /// Its engine, to drive.
    pub fn station_mut(&mut self) -> Option<&mut Station> {
        match &mut self.stage {
            Stage::Serving(station) => Some(station),
            _ => None,
        }
    }

    /// Its facts, once known.
    pub fn info(&self) -> Option<&DeviceInfo> {
        match &self.stage {
            Stage::Attaching(info) => Some(info),
            Stage::Serving(station) => Some(station.info()),
            Stage::Probing | Stage::Lost => None,
        }
    }

    /// Its status: the engine's, or that of a radio nothing drives yet.
    pub fn status(&self) -> WlanStatus {
        if let Some(station) = self.station() {
            return station.status(self.iface);
        }
        WlanStatus {
            iface: self.iface,
            radio: false,
            state: WlanState::Off,
            attempt: 0,
            outcome: JoinOutcome::None,
            failure: if matches!(self.stage, Stage::Lost) {
                JoinFailure::DeviceFault
            } else {
                JoinFailure::None
            },
            failure_code: 0,
            link: None,
            scans: 0,
            asked: AskedJoin::NONE,
        }
    }

    /// Its record in the interface listing.
    pub fn record(&self) -> WlanInterfaceRecord {
        let (bands, permanent) = self
            .info()
            .map_or((BandSet::EMPTY, MacAddress::new([0; 6])), |info| {
                (info.bands, info.permanent)
            });
        WlanInterfaceRecord {
            status: self.status(),
            bands,
            permanent,
        }
    }
}
