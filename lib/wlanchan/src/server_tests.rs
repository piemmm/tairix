//! Admission, dispatch, paging and what the radio reports, against a radio
//! that records what it was asked.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::ipc::IPC_MEMORY_RETRY_NS;

use tairix_abi::driver::net::AttachedTo;
use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, BssRecord, DeviceFeatures, DeviceInfo, JoinParams, KeyParams,
    RegChannels, ResultsPage, ScanRequest, ScanStatus, SignalReport, WlanChannelRequest, WlanEvent,
    WLAN_CHANNEL_MAX_REPLY, WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::wlan::{AkmSet, Band, BandSet, Channel, ChannelWidth, CipherSet};
use tairix_abi::{CapabilitySummary, Errno, Origin, ProcId, TrustDomain};

use super::{Answer, Radio, Reports, WlanChannelServer};
use crate::table::BSS_MAX_AGE_NS;

#[derive(Default)]
struct Mock {
    asked: Vec<&'static str>,
    detached: bool,
    /// A hardware switch moved, to be reported.
    switched: Option<bool>,
}

impl Radio for Mock {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
            bands: BandSet::of(Band::Ghz2_4),
            ciphers: CipherSet::EMPTY,
            akms: AkmSet::EMPTY,
            features: DeviceFeatures::empty(),
            max_scan_ssids: 4,
            country: *b"XX",
            channels: RegChannels::new(&[]).unwrap(),
        }
    }

    fn scan(&mut self, scan: &ScanRequest, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.asked.push("scan");
        reports.heard(&BssRecord {
            bssid: MacAddress::new([2, 0, 0, 0, 0, 1]),
            channel: Channel::new(Band::Ghz2_4, 1).unwrap(),
            signal_dbm: -55,
            beacon_interval: 100,
            capability: 0x0401,
            age_ms: 0,
            ies: &[],
        })?;
        reports.post(&WlanEvent::ScanDone {
            id: scan.id,
            status: ScanStatus::Complete,
        });
        Ok(())
    }

    fn join(&mut self, _join: &JoinParams<'_>, _reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.asked.push("join");
        Ok(())
    }

    fn auth_tx(
        &mut self,
        _join: u32,
        _body: &[u8],
        _reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.asked.push("auth_tx");
        Err(Errno::Stale)
    }

    fn auth_done(
        &mut self,
        _join: u32,
        _status: u16,
        _pmkid: &[u8; 16],
        _reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.asked.push("auth_done");
        Ok(())
    }

    fn eapol_tx(
        &mut self,
        _join: u32,
        _frame: &[u8],
        _reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.asked.push("eapol_tx");
        Ok(())
    }

    fn set_key(&mut self, _join: u32, _key: &KeyParams<'_>) -> Result<(), Errno> {
        self.asked.push("set_key");
        Ok(())
    }

    fn open_port(&mut self, _join: u32, _attachment: AttachedTo) -> Result<(), Errno> {
        self.asked.push("open_port");
        Ok(())
    }

    fn disconnect(&mut self, _reason: u16) -> Result<(), Errno> {
        self.asked.push("disconnect");
        Ok(())
    }

    fn set_radio(&mut self, _on: bool) -> Result<(), Errno> {
        self.asked.push("radio");
        Ok(())
    }

    fn set_country(&mut self, _alpha2: [u8; 2]) -> Result<(), Errno> {
        self.asked.push("country");
        Ok(())
    }

    fn set_power_save(&mut self, _on: bool) -> Result<(), Errno> {
        self.asked.push("power_save");
        Ok(())
    }

    fn signal(&mut self) -> Result<SignalReport, Errno> {
        Ok(SignalReport {
            signal_dbm: -61,
            noise_dbm: -95,
            tx_rate_kbps: 1,
            rx_rate_kbps: 2,
            width: Some(ChannelWidth::Mhz20),
        })
    }

    fn set_thresholds(&mut self, _low_dbm: i8, _high_dbm: i8) -> Result<(), Errno> {
        Err(Errno::NotSupported)
    }

    fn detach(&mut self) {
        self.detached = true;
    }

    fn report(&mut self, reports: &mut Reports<'_>) {
        if let Some(on) = self.switched.take() {
            reports.post(&WlanEvent::RadioChanged { on });
        }
    }
}

fn origin(uid: u32, instance: u8) -> Origin {
    Origin::new(
        TrustDomain::User,
        uid,
        uid,
        u64::from(instance),
        ProcId::from_raw([instance; 16]),
        CapabilitySummary::EMPTY,
        tairix_abi::ORIGIN_CONSOLE_NONE,
    )
}

fn wland(instance: u8) -> Origin {
    origin(tairix_abi::system_account::WLAND_UID, instance)
}

/// The event port `slot` of the service instance `instance`.
fn port(instance: u8, slot: u64) -> u64 {
    wlan_notify_endpoint_for(u64::from(instance), slot).unwrap()
}

/// A radio and its channel, as the driver holds them.
#[derive(Default)]
struct Driver {
    server: WlanChannelServer,
    radio: Mock,
    /// How long after the start the driver is asked.
    later: u64,
}

impl Driver {
    fn ask(&mut self, caller: &Origin, request: &WlanChannelRequest<'_>) -> Vec<u8> {
        let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
        let len = request.encode(&mut frame).unwrap();
        let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        let answer = self.answer(caller, &frame[..len], &mut reply);
        reply.truncate(answer.reply_len());
        reply
    }

    fn answer(&mut self, caller: &Origin, request: &[u8], reply: &mut [u8]) -> Answer {
        self.server
            .handle(&mut self.radio, caller, request, 5 + self.later, reply)
    }

    fn status(&mut self, caller: &Origin, request: &WlanChannelRequest<'_>) -> Result<(), Errno> {
        decode_status_reply(&self.ask(caller, request))
    }

    fn attach(&mut self, instance: u8, slot: u64) {
        self.status(
            &wland(instance),
            &WlanChannelRequest::Attach {
                notify_endpoint: port(instance, slot),
            },
        )
        .unwrap();
    }

    /// What reaches the service's port, and where.
    fn flushed(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut inbox = Vec::new();
        self.server.flush(&mut self.radio, |port, frame| {
            inbox.push((port, frame.to_vec()));
            Ok(())
        });
        inbox
    }
}

fn events(inbox: &[(u64, Vec<u8>)]) -> Vec<(u64, WlanEvent<'_>)> {
    inbox
        .iter()
        .map(|(port, frame)| (*port, WlanEvent::decode(frame).unwrap()))
        .collect()
}

#[test]
fn only_the_wireless_service_may_call() {
    let mut driver = Driver::default();
    for stranger in [origin(1000, 1), origin(0, 2)] {
        assert_eq!(
            driver.status(&stranger, &WlanChannelRequest::Info),
            Err(Errno::PermissionDenied)
        );
        assert_eq!(
            driver.status(
                &stranger,
                &WlanChannelRequest::Attach { notify_endpoint: 9 }
            ),
            Err(Errno::PermissionDenied)
        );
    }
    driver.radio.switched = Some(true);
    driver.server.collect(&mut driver.radio, 1);
    assert!(driver.flushed().is_empty(), "nobody is attached");
}

#[test]
fn info_answers_before_attach_and_everything_else_waits_for_it() {
    let mut driver = Driver::default();
    let info = DeviceInfo::decode_reply(&driver.ask(&wland(1), &WlanChannelRequest::Info)).unwrap();
    assert_eq!(info.country, *b"XX");
    assert_eq!(
        driver.status(&wland(1), &WlanChannelRequest::Disconnect { reason: 3 }),
        Err(Errno::NotAttached)
    );
    assert!(driver.radio.asked.is_empty());
}

#[test]
fn only_the_attached_instance_steers_and_an_attach_starts_afresh() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    assert!(!driver.radio.detached, "nothing came before it");
    assert_eq!(
        driver.status(&wland(2), &WlanChannelRequest::Radio { on: true }),
        Err(Errno::NotAttached),
        "another instance of the account"
    );
    driver
        .status(&wland(1), &WlanChannelRequest::Radio { on: true })
        .unwrap();
    driver.radio.switched = Some(false);
    driver.server.collect(&mut driver.radio, 1);
    driver.attach(2, 10);
    assert!(
        driver.radio.detached,
        "the restarted service finds the radio idle"
    );
    assert!(
        driver.flushed().is_empty(),
        "what the old instance was owed is not the new one's"
    );
    driver.radio.switched = Some(true);
    driver.server.collect(&mut driver.radio, 2);
    assert_eq!(
        events(&driver.flushed()),
        [(port(2, 10), WlanEvent::RadioChanged { on: true })]
    );
    assert_eq!(
        driver.status(&wland(1), &WlanChannelRequest::Radio { on: false }),
        Err(Errno::NotAttached),
        "the stale instance lost the radio"
    );
    driver.radio.detached = false;
    driver
        .status(&wland(2), &WlanChannelRequest::Detach)
        .unwrap();
    assert!(driver.radio.detached);
    driver.radio.switched = Some(false);
    driver.server.collect(&mut driver.radio, 3);
    assert!(driver.flushed().is_empty());
}

#[test]
fn a_scan_fills_the_table_the_service_pages_and_its_end_is_owed() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    let scan = ScanRequest::new(4, true, None, &[], &[]).unwrap();
    driver
        .status(&wland(1), &WlanChannelRequest::Scan(scan))
        .unwrap();
    let reply = driver.ask(
        &wland(1),
        &WlanChannelRequest::Results {
            offset: 0,
            limit: 16,
        },
    );
    let mut page = ResultsPage::decode(&reply).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.next().unwrap().signal_dbm, -55);
    assert_eq!(
        events(&driver.flushed()),
        [(
            port(1, 9),
            WlanEvent::ScanDone {
                id: 4,
                status: ScanStatus::Complete
            }
        )]
    );
    driver
        .status(&wland(1), &WlanChannelRequest::Radio { on: false })
        .unwrap();
    let reply = driver.ask(
        &wland(1),
        &WlanChannelRequest::Results {
            offset: 0,
            limit: 16,
        },
    );
    assert_eq!(
        ResultsPage::decode(&reply).unwrap().total,
        0,
        "an off radio has heard nothing"
    );
}

/// Regression: nothing aged the table, so an access point gone for good was
/// paged to the service for as long as the driver ran.
#[test]
fn a_bss_not_heard_again_is_gone_from_the_next_walk() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    let scan = ScanRequest::new(4, true, None, &[], &[]).unwrap();
    driver
        .status(&wland(1), &WlanChannelRequest::Scan(scan))
        .unwrap();
    let walk = |driver: &mut Driver| {
        let reply = driver.ask(
            &wland(1),
            &WlanChannelRequest::Results {
                offset: 0,
                limit: 16,
            },
        );
        ResultsPage::decode(&reply).unwrap().total
    };
    assert_eq!(walk(&mut driver), 1);
    driver.later = BSS_MAX_AGE_NS;
    assert_eq!(walk(&mut driver), 1, "heard within the age");
    driver.later = BSS_MAX_AGE_NS + 1;
    assert_eq!(walk(&mut driver), 0);
}

/// Regression: an attach could name any port, so the driver carried the
/// radio's events wherever its caller pointed it.
#[test]
fn an_attach_naming_a_port_not_its_callers_own_is_refused() {
    let mut driver = Driver::default();
    for stray in [
        port(2, 9),
        9,
        tairix_abi::driver::net_channel::notify_endpoint_for(1, 9).unwrap(),
    ] {
        assert_eq!(
            driver.status(
                &wland(1),
                &WlanChannelRequest::Attach {
                    notify_endpoint: stray
                }
            ),
            Err(Errno::PermissionDenied)
        );
    }
    assert_eq!(
        driver.status(&wland(1), &WlanChannelRequest::Signal),
        Err(Errno::NotAttached)
    );
}

#[test]
fn the_radios_answers_and_refusals_reach_the_service() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    let report =
        SignalReport::decode_reply(&driver.ask(&wland(1), &WlanChannelRequest::Signal)).unwrap();
    assert_eq!(report.signal_dbm, -61);
    assert_eq!(
        driver.status(
            &wland(1),
            &WlanChannelRequest::AuthTx {
                join: 1,
                body: &[3, 0]
            }
        ),
        Err(Errno::Stale)
    );
    assert_eq!(
        driver.status(
            &wland(1),
            &WlanChannelRequest::Thresholds {
                low_dbm: -80,
                high_dbm: -60
            }
        ),
        Err(Errno::NotSupported)
    );
    let mut garbage = [0u8; 12];
    garbage[..4].copy_from_slice(b"WCRQ");
    let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
    let answer = driver.answer(&wland(1), &garbage, &mut reply);
    assert!(
        matches!(answer, Answer::Replied(_)),
        "a malformed frame is answered, not a refusal of its caller"
    );
    assert!(decode_status_reply(&reply[..answer.reply_len()]).is_err());
}

#[test]
fn a_refusal_for_who_called_is_told_apart_for_the_audit() {
    let mut driver = Driver::default();
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = WlanChannelRequest::Radio { on: true }
        .encode(&mut frame)
        .unwrap();
    let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
    assert!(matches!(
        driver.answer(&origin(1000, 1), &frame[..len], &mut reply),
        Answer::Refused(_)
    ));
    assert!(matches!(
        driver.answer(&wland(1), &frame[..len], &mut reply),
        Answer::Refused(_)
    ));
    driver.attach(1, 9);
    assert!(matches!(
        driver.answer(&wland(2), &frame[..len], &mut reply),
        Answer::Refused(_)
    ));
    assert!(matches!(
        driver.answer(&wland(1), &frame[..len], &mut reply),
        Answer::Replied(_)
    ));
}

#[test]
fn the_driver_reports_events_only_while_a_service_listens() {
    let mut driver = Driver::default();
    driver.radio.switched = Some(false);
    driver.server.collect(&mut driver.radio, 1);
    driver.attach(1, 9);
    assert!(driver.flushed().is_empty());
    driver.radio.switched = Some(true);
    driver.server.collect(&mut driver.radio, 1);
    assert_eq!(
        events(&driver.flushed()),
        [(port(1, 9), WlanEvent::RadioChanged { on: true })]
    );
}

#[test]
fn a_service_whose_port_is_gone_lets_the_radio_go() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    driver.radio.switched = Some(true);
    driver.server.collect(&mut driver.radio, 1);
    driver
        .server
        .flush(&mut driver.radio, |_, _| Err(Errno::NotFound));
    assert!(driver.radio.detached, "nobody supervises the network now");
    assert_eq!(
        driver.status(&wland(1), &WlanChannelRequest::Radio { on: false }),
        Err(Errno::NotAttached)
    );
}

#[test]
fn a_port_without_room_is_waited_on_and_one_without_memory_retried() {
    let mut driver = Driver::default();
    driver.attach(1, 9);
    driver.radio.switched = Some(true);
    driver.server.collect(&mut driver.radio, 1);
    driver
        .server
        .flush(&mut driver.radio, |_, _| Err(Errno::WouldBlock));
    assert_eq!(driver.server.room(), Some(port(1, 9)));
    assert!(!driver.server.starved());
    let mut inbox = Vec::new();
    driver.server.retry_room(&mut driver.radio, |port, frame| {
        inbox.push((port, frame.to_vec()));
        Ok(())
    });
    assert_eq!(
        events(&inbox),
        [(port(1, 9), WlanEvent::RadioChanged { on: true })]
    );
    assert_eq!(driver.server.room(), None);

    driver.radio.switched = Some(false);
    driver.server.collect(&mut driver.radio, 2);
    driver
        .server
        .flush(&mut driver.radio, |_, _| Err(Errno::OutOfMemory));
    assert!(driver.server.starved());
    assert_eq!(
        driver
            .server
            .retry_starved(&mut driver.radio, 100, |_, _| Ok(())),
        Some(IPC_MEMORY_RETRY_NS)
    );
    let mut inbox = Vec::new();
    assert_eq!(
        driver.server.retry_starved(
            &mut driver.radio,
            100 + IPC_MEMORY_RETRY_NS,
            |port, frame| {
                inbox.push((port, frame.to_vec()));
                Ok(())
            }
        ),
        None
    );
    assert_eq!(
        events(&inbox),
        [(port(1, 9), WlanEvent::RadioChanged { on: false })]
    );
}
