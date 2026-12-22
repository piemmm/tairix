//! The session's Wi-Fi (`plans/WIRELESS.md` §8): what the bar shows of the
//! wireless service, over the one-trip-at-a-time desk every surface of it
//! shares (`tairix_wlanclient::trip`).
//!
//! The bar reads the radios and the networks around the one it speaks for; a
//! refused command, or a join the session asked that failed, is raised for
//! the user to read.

use alloc::vec::Vec;

use tairix_abi::notice::WirelessMoves;
use tairix_abi::wlan::WlanAccess;
use tairix_log::EventId;
use tairix_taskbar::WifiState;
use tairix_wlanclient::trip::{primary, Alert, Answer, Command, Desk, Job, Reads};

/// Diagnostic event id: the bar first speaks for a radio, so its network
/// signal opens the Wi-Fi panel.
pub const WIFI_RADIO_SHOWN: EventId = EventId(20_054);

/// The exact message [`WIFI_RADIO_SHOWN`] is emitted with.
pub const WIFI_RADIO_SHOWN_MESSAGE: &str = "the bar speaks for a Wi-Fi radio";

/// Diagnostic event id: the open Wi-Fi panel lists networks on screen;
/// carries how many.
pub const WIFI_PANEL_LISTED: EventId = EventId(20_055);

/// The exact message [`WIFI_PANEL_LISTED`] is emitted with.
pub const WIFI_PANEL_LISTED_MESSAGE: &str = "the Wi-Fi panel lists networks";

/// What the bar reads after each trip: the networks around the radio it
/// speaks for, and nothing remembered.
const BAR_READS: Reads = Reads {
    networks: None,
    known: false,
};

/// What a landed round trip asks of the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Landed {
    /// What the bar shows now.
    pub shown: Option<WifiState>,
    /// Whether the bar speaks for a radio now and did not before.
    pub appeared: bool,
    /// What the user is to read, in the order to read it.
    pub alerts: Vec<Alert>,
}

/// The session's side of the wireless service.
#[derive(Default)]
pub struct WifiSession {
    desk: Desk,
    /// Whether the bar speaks for a radio.
    showing: bool,
}

impl WifiSession {
    /// A session that has asked for nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            desk: Desk::new(),
            showing: false,
        }
    }

    /// Ask for `command`; the latest of its kind for its radio is the one
    /// meant.
    pub fn ask(&mut self, command: Command) {
        self.desk.ask(command);
    }

    /// Ask for everything the bar shows to be read again.
    pub fn refresh(&mut self) {
        self.desk.refresh();
    }

    /// The service's counts moved to `moves`: read again what moved, or
    /// everything where they could not be read.
    pub fn moved(&mut self, moves: Option<WirelessMoves>) {
        self.desk.moved(moves);
    }

    /// The round trip to start, if one is owed and none is out.
    pub fn next_job(&mut self) -> Option<Job> {
        self.desk.next_job(BAR_READS)
    }

    /// Adopt a landed round trip. A radio this session may not read, or
    /// whose readings did not come back, is no radio to the bar.
    pub fn landed(&mut self, mut answer: Answer) -> Landed {
        let alerts = self.desk.landed(&mut answer).collect();
        let shown = match (answer.access, answer.radios, answer.networks) {
            (Ok(access @ (WlanAccess::Read | WlanAccess::Control)), Ok(radios), networks) => {
                primary(&radios).map(|status| WifiState {
                    status: *status,
                    networks,
                    may_change: access == WlanAccess::Control,
                })
            }
            _ => None,
        };
        let appeared = shown.is_some() && !self.showing;
        self.showing = shown.is_some();
        Landed {
            shown,
            appeared,
            alerts,
        }
    }
}

#[cfg(test)]
#[path = "wifi_tests.rs"]
mod tests;
