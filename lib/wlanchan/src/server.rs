//! The driver-side handler of `wlanchan-v1`: admission, the requests, the
//! results table, and the events owed to the wireless service.
//!
//! [`WlanChannelServer`] is the pure engine a radio's driver drives: the
//! driver owns the device and the endpoint, and hands each request with its
//! caller's attested origin and its radio to [`WlanChannelServer::handle`],
//! which answers the reply frame. What the radio reports — a BSS heard, a
//! handshake frame, a departure — goes in through [`Reports`], from a request
//! or from [`WlanChannelServer::collect`], and out to the service's port
//! through [`WlanChannelServer::flush`].
//!
//! The server never holds the radio: a radio is the same device that serves
//! its frames over `netchan-v1`, and that channel holds it.
//!
//! # Admission
//!
//! Only the wireless service's account may call at all. `Info` and `Attach`
//! are its to make at any time; every other request is the attached
//! instance's alone, so a second process of that account, or a stale one,
//! cannot steer a radio another instance drives. Every `Attach` starts
//! afresh: the attachment before it is let go and its network left, so a
//! restarted service finds the radio idle rather than joined to a network
//! nobody supervises. An `Attach` names one of its caller's own event ports,
//! or is refused: the driver carries events to no one else's mailbox.

use tairix_abi::driver::net::AttachedTo;
use tairix_abi::driver::wlan_channel::{
    is_wlan_notify_endpoint_of, BssRecord, DeviceInfo, JoinParams, KeyParams, ScanRequest,
    SignalReport, WlanChannelRequest, WlanEvent, INFO_REPLY_MAX,
};
use tairix_abi::reply::write_status_reply;
use tairix_abi::wlan::from_wireless_service;
use tairix_abi::{Errno, Origin, ProcId};

use crate::owed::{Flushed, Owed};
use crate::table::BssTable;

/// What a radio's operations may report as they happen.
pub struct Reports<'a> {
    table: &'a mut BssTable,
    owed: Option<&'a mut Owed>,
    now_ns: u64,
}

impl Reports<'_> {
    /// A BSS was heard.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a record past the channel's bounds.
    pub fn heard(&mut self, record: &BssRecord<'_>) -> Result<(), Errno> {
        self.table.heard(record, self.now_ns)
    }

    /// Tell the attached service `event`; with nothing attached there is
    /// nobody to tell.
    pub fn post(&mut self, event: &WlanEvent<'_>) {
        if let Some(owed) = self.owed.as_deref_mut() {
            owed.push(event);
        }
    }

    /// `lost` events the radio gave up before it could post them, counted
    /// with the service's own.
    pub fn lost(&mut self, lost: u64) {
        if let Some(owed) = self.owed.as_deref_mut() {
            owed.count_lost(lost);
        }
    }

    /// The time the report is made at.
    #[must_use]
    pub const fn now_ns(&self) -> u64 {
        self.now_ns
    }
}

/// A Wi-Fi radio, as its driver drives it. Each operation that starts work
/// the radio finishes later reports through `reports` when it does; one the
/// radio finishes at once may report before it returns.
pub trait Radio {
    /// The radio's facts.
    fn info(&self) -> DeviceInfo;
    /// Start a scan, ending with [`WlanEvent::ScanDone`].
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn scan(&mut self, scan: &ScanRequest, reports: &mut Reports<'_>) -> Result<(), Errno>;
    /// Start a join, leaving any network the radio is in.
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn join(&mut self, join: &JoinParams<'_>, reports: &mut Reports<'_>) -> Result<(), Errno>;
    /// Send an SAE body for `join`.
    ///
    /// # Errors
    ///
    /// [`Errno::Stale`] for a join the radio has left, or its refusal.
    fn auth_tx(&mut self, join: u32, body: &[u8], reports: &mut Reports<'_>) -> Result<(), Errno>;
    /// The host's SAE for `join` ended with `status`.
    ///
    /// # Errors
    ///
    /// [`Errno::Stale`] for a join the radio has left, or its refusal.
    fn auth_done(
        &mut self,
        join: u32,
        status: u16,
        pmkid: &[u8; 16],
        reports: &mut Reports<'_>,
    ) -> Result<(), Errno>;
    /// Send an EAPOL frame for `join`.
    ///
    /// # Errors
    ///
    /// [`Errno::Stale`] for a join the radio has left, or its refusal.
    fn eapol_tx(&mut self, join: u32, frame: &[u8], reports: &mut Reports<'_>)
        -> Result<(), Errno>;
    /// Install a key for `join`, once every EAPOL frame sent before it has
    /// left the radio.
    ///
    /// # Errors
    ///
    /// [`Errno::Stale`] for a join the radio has left, or its refusal.
    fn set_key(&mut self, join: u32, key: &KeyParams<'_>) -> Result<(), Errno>;
    /// Open `join`'s controlled port, telling the stack what it means.
    ///
    /// # Errors
    ///
    /// [`Errno::Stale`] for a join the radio has left, or its refusal.
    fn open_port(&mut self, join: u32, attachment: AttachedTo) -> Result<(), Errno>;
    /// Leave the network, answering once it has.
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn disconnect(&mut self, reason: u16) -> Result<(), Errno>;
    /// Turn the radio on or off.
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn set_radio(&mut self, on: bool) -> Result<(), Errno>;
    /// Apply a country's regulatory rules.
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn set_country(&mut self, alpha2: [u8; 2]) -> Result<(), Errno>;
    /// Turn power saving on or off.
    ///
    /// # Errors
    ///
    /// The radio's refusal.
    fn set_power_save(&mut self, on: bool) -> Result<(), Errno>;
    /// The joined link's signal and rates.
    ///
    /// # Errors
    ///
    /// The radio's refusal, or [`Errno::NotConnected`] while joined to
    /// nothing.
    fn signal(&mut self) -> Result<SignalReport, Errno>;
    /// Report the signal when it crosses these.
    ///
    /// # Errors
    ///
    /// The radio's refusal; [`Errno::NotSupported`] for a radio without the
    /// ability.
    fn set_thresholds(&mut self, low_dbm: i8, high_dbm: i8) -> Result<(), Errno>;
    /// The service let the radio go: leave any network and stop reporting.
    fn detach(&mut self);
    /// Do the device's own work, before it reports: read what its frame path
    /// left waiting, and act on what its events asked for.
    fn serve(&mut self) {}
    /// Report what the radio has raised since it last reported: the device
    /// signalled, or its frame path ran. Does no device work.
    fn report(&mut self, reports: &mut Reports<'_>);

    /// Whether the radio has work it has not finished — frames still to read
    /// off a bus it drains itself — so its loop runs the device's wake again
    /// before it parks, serving whatever else is ready first.
    fn busy(&self) -> bool {
        false
    }

    /// Whether the radio has failed, serving nothing until its driver
    /// restarts: its loop tells the service, then ends so the driver is
    /// loaded again.
    fn failed(&self) -> bool {
        false
    }
}

/// What a request came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Answer {
    /// Answered with a reply of this length.
    Replied(usize),
    /// Refused for who called — not the wireless service, or not the
    /// instance attached — with a status reply of this length.
    Refused(usize),
}

impl Answer {
    /// The reply's length.
    #[must_use]
    pub const fn reply_len(self) -> usize {
        match self {
            Self::Replied(len) | Self::Refused(len) => len,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Attached {
    instance: ProcId,
    port: u64,
}

/// The driver-side handler of one radio's control channel.
#[derive(Default)]
pub struct WlanChannelServer {
    table: BssTable,
    owed: Owed,
    attached: Option<Attached>,
}

impl WlanChannelServer {
    /// Let `radio` do its device's work, then report at `now_ns` what it has
    /// raised, for the attached service.
    pub fn collect<R: Radio>(&mut self, radio: &mut R, now_ns: u64) {
        radio.serve();
        let owed = self.attached.is_some().then_some(&mut self.owed);
        radio.report(&mut Reports {
            table: &mut self.table,
            owed,
            now_ns,
        });
    }

    /// Post what the attached service is owed through `send`. A service
    /// whose port is gone has let `radio` go.
    pub fn flush<R, F>(&mut self, radio: &mut R, send: F)
    where
        R: Radio,
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        let Some(attached) = self.attached else {
            return;
        };
        if self.owed.flush(attached.port, send) == Flushed::PortGone {
            self.release(radio);
        }
    }

    /// Room at the service's port: post what waited for it.
    pub fn retry_room<R, F>(&mut self, radio: &mut R, send: F)
    where
        R: Radio,
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        let Some(attached) = self.attached else {
            return;
        };
        if self.owed.retry_room(attached.port, send) == Flushed::PortGone {
            self.release(radio);
        }
    }

    /// The memory retry at `now_ns`, answering how long the loop may park
    /// before the next falls due while what is owed waits on kernel memory.
    pub fn retry_starved<R, F>(&mut self, radio: &mut R, now_ns: u64, send: F) -> Option<u64>
    where
        R: Radio,
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        if let Some(attached) = self.attached {
            if self.owed.retry_starved(now_ns, attached.port, send) == Flushed::PortGone {
                self.release(radio);
            }
        }
        self.owed.next_retry(now_ns)
    }

    /// The port whose room member the driver's loop must arm: the service's,
    /// while what is owed there waits for room.
    #[must_use]
    pub fn room(&self) -> Option<u64> {
        self.attached
            .filter(|_| self.owed.wants_room())
            .map(|attached| attached.port)
    }

    /// The room member could not be armed: what waits for room waits on the
    /// timed retry instead.
    pub fn watch_refused(&mut self) {
        self.owed.watch_refused();
    }

    /// Whether what is owed waits on kernel memory, so the loop must time its
    /// retry.
    #[must_use]
    pub fn starved(&self) -> bool {
        self.owed.starved()
    }

    /// How many events the service never got, once the count has doubled
    /// since it was last taken.
    pub fn lost_to_report(&mut self) -> Option<u64> {
        self.owed.lost_to_report()
    }

    /// The attached service is gone: let the radio go.
    fn release<R: Radio>(&mut self, radio: &mut R) {
        if self.attached.take().is_some() {
            radio.detach();
        }
        self.owed.clear();
    }

    /// Answer `request` from `caller` to `radio` at `now_ns` into `reply`.
    pub fn handle<R: Radio>(
        &mut self,
        radio: &mut R,
        caller: &Origin,
        request: &[u8],
        now_ns: u64,
        reply: &mut [u8],
    ) -> Answer {
        if !from_wireless_service(caller) {
            return Answer::Refused(write_status_reply(Err(Errno::PermissionDenied), reply));
        }
        let request = match WlanChannelRequest::decode(request) {
            Ok(request) => request,
            Err(errno) => return Answer::Replied(write_status_reply(Err(errno), reply)),
        };
        let instance = caller.proc_id();
        match request {
            WlanChannelRequest::Info => {
                let mut out = [0u8; INFO_REPLY_MAX];
                return Answer::Replied(match radio.info().encode_reply(&mut out) {
                    Ok(len) => {
                        reply[..len].copy_from_slice(&out[..len]);
                        len
                    }
                    Err(errno) => write_status_reply(Err(errno), reply),
                });
            }
            WlanChannelRequest::Attach { notify_endpoint } => {
                if !is_wlan_notify_endpoint_of(caller.pid(), notify_endpoint) {
                    return Answer::Refused(write_status_reply(
                        Err(Errno::PermissionDenied),
                        reply,
                    ));
                }
                self.release(radio);
                self.attached = Some(Attached {
                    instance,
                    port: notify_endpoint,
                });
                return Answer::Replied(write_status_reply(Ok(()), reply));
            }
            _ => {}
        }
        if self
            .attached
            .is_none_or(|attached| attached.instance != instance)
        {
            return Answer::Refused(write_status_reply(Err(Errno::NotAttached), reply));
        }
        Answer::Replied(match request {
            WlanChannelRequest::Results { offset, limit } => {
                // Aged once as a walk begins, so its later pages read the
                // same entries.
                if offset == 0 {
                    self.table.expire(now_ns);
                }
                match self.table.page(offset, limit, now_ns, reply) {
                    Ok(len) => len,
                    Err(errno) => write_status_reply(Err(errno), reply),
                }
            }
            WlanChannelRequest::Signal => match radio.signal() {
                Ok(report) => {
                    let frame = report.encode_reply();
                    reply[..frame.len()].copy_from_slice(&frame);
                    frame.len()
                }
                Err(errno) => write_status_reply(Err(errno), reply),
            },
            request => {
                let result = self.act(radio, &request, now_ns);
                write_status_reply(result, reply)
            }
        })
    }

    fn act<R: Radio>(
        &mut self,
        radio: &mut R,
        request: &WlanChannelRequest<'_>,
        now_ns: u64,
    ) -> Result<(), Errno> {
        let mut reports = Reports {
            table: &mut self.table,
            owed: Some(&mut self.owed),
            now_ns,
        };
        match *request {
            WlanChannelRequest::Detach => {
                self.release(radio);
                Ok(())
            }
            WlanChannelRequest::Scan(scan) => radio.scan(&scan, &mut reports),
            WlanChannelRequest::Join(join) => radio.join(&join, &mut reports),
            WlanChannelRequest::AuthTx { join, body } => radio.auth_tx(join, body, &mut reports),
            WlanChannelRequest::AuthDone {
                join,
                status,
                pmkid,
            } => radio.auth_done(join, status, &pmkid, &mut reports),
            WlanChannelRequest::EapolTx { join, frame } => {
                radio.eapol_tx(join, frame, &mut reports)
            }
            WlanChannelRequest::SetKey { join, key } => radio.set_key(join, &key),
            WlanChannelRequest::OpenPort { join, attachment } => radio.open_port(join, attachment),
            WlanChannelRequest::Disconnect { reason } => radio.disconnect(reason),
            WlanChannelRequest::Radio { on } => {
                let result = radio.set_radio(on);
                if result.is_ok() && !on {
                    self.table.clear();
                }
                result
            }
            WlanChannelRequest::Country { alpha2 } => radio.set_country(alpha2),
            WlanChannelRequest::PowerSave { on } => radio.set_power_save(on),
            WlanChannelRequest::Thresholds { low_dbm, high_dbm } => {
                radio.set_thresholds(low_dbm, high_dbm)
            }
            WlanChannelRequest::Info
            | WlanChannelRequest::Attach { .. }
            | WlanChannelRequest::Results { .. }
            | WlanChannelRequest::Signal => Err(Errno::OutOfRange),
        }
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
