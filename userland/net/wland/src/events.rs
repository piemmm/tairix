//! The wireless service's audit and diagnostic event ids, from its
//! registered range (`43_000..44_000`).

use tairix_log::EventId;

/// The service's endpoint is bound and it serves.
pub const READY: EventId = EventId(43_000);
/// A radio was handed over (`iface`, `channel`).
pub const DEVICE_BOUND: EventId = EventId(43_001);
/// A radio's device left, and the service let it go (`iface`).
pub const DEVICE_UNBOUND: EventId = EventId(43_002);
/// A radio's driver refused it or stopped answering (`iface`, `error`).
pub const DEVICE_LOST: EventId = EventId(43_003);
/// A radio failed and is unusable until its driver restarts (`iface`,
/// `code`).
pub const DEVICE_FAULT: EventId = EventId(43_004);
/// A join was asked for (`iface`, `ssid`, `uid`, and `error` when it was
/// refused).
pub const JOIN_REQUESTED: EventId = EventId(43_005);
/// A request was refused for who asked (`uid`, `op`, `error`).
pub const REQUEST_REFUSED: EventId = EventId(43_006);
/// A radio joined a network (`iface`, `ssid`, `bssid`, `roam`).
pub const CONNECTED: EventId = EventId(43_007);
/// A radio left a network (`iface`, `ssid`, `reason`, `by_peer`,
/// `requested`).
pub const DISCONNECTED: EventId = EventId(43_008);
/// A join failed on its credential (`iface`, `ssid`).
pub const CREDENTIAL_FAILED: EventId = EventId(43_009);
/// A join failed for another reason (`iface`, `ssid`, `failure`, `code`).
pub const JOIN_FAILED: EventId = EventId(43_010);
/// A remembered network was forgotten (`ssid`, `uid`).
pub const FORGOTTEN: EventId = EventId(43_011);
/// The machine's Wi-Fi policy was applied (`control`, `country`).
pub const POLICY_APPLIED: EventId = EventId(43_012);
/// The store could not be read as a document and was set aside (`error`).
pub const STORE_DAMAGED: EventId = EventId(43_013);
/// The store could not be written (`error`).
pub const STORE_WRITE_FAILED: EventId = EventId(43_014);
/// A radio refused a setting that changes nothing joined (`iface`,
/// `error`).
pub const SETTING_REFUSED: EventId = EventId(43_015);
/// A network's access points ended WPA3 transition; it is never again joined
/// with a PSK (`ssid`).
pub const WPA3_ONLY: EventId = EventId(43_016);
/// A radio's association request carried another RSN element than the join
/// gave it (`iface`, `ssid`, `asked`, `sent`).
pub const REQUEST_REWRITTEN: EventId = EventId(43_017);

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [EventId; 18] = [
        READY,
        DEVICE_BOUND,
        DEVICE_UNBOUND,
        DEVICE_LOST,
        DEVICE_FAULT,
        JOIN_REQUESTED,
        REQUEST_REFUSED,
        CONNECTED,
        DISCONNECTED,
        CREDENTIAL_FAILED,
        JOIN_FAILED,
        FORGOTTEN,
        POLICY_APPLIED,
        STORE_DAMAGED,
        STORE_WRITE_FAILED,
        SETTING_REFUSED,
        WPA3_ONLY,
        REQUEST_REWRITTEN,
    ];

    #[test]
    fn ids_are_unique_and_inside_the_registered_range() {
        assert!(ALL
            .iter()
            .all(|&id| tairix_log::registry::WLAND.contains(id)));
        let mut ids = ALL.map(|id| id.0);
        ids.sort_unstable();
        assert!(
            ids.windows(2).all(|pair| pair[0] != pair[1]),
            "duplicate wland EventId"
        );
    }
}
