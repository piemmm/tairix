//! The wireless service's core: its radios, what it remembers, the machine's
//! policy and the seat, and every request and reply. Pure — the kernel is
//! behind [`Io`] — so the whole service is driven on the host.
//!
//! Each radio has at most one call in flight to its driver, posted and reaped
//! asynchronously, so a radio that is slow to answer holds up nothing else:
//! not another radio, and never a client.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{
    DeviceInfo, WlanChannelRequest, WlanEvent, WLAN_CHANNEL_MAX_REQUEST, WLAN_EVENT_MAX,
    WLAN_NOTIFY_SLOTS,
};
use tairix_abi::notice::WirelessMoves;
use tairix_abi::reply::{encode_page_reply_from, encode_status_reply, write_status_reply};
use tairix_abi::seat::DisplayLease;
use tairix_abi::wlan::{
    encode_access_reply, encode_join_reply, IfName, JoinFailure, JoinFlags, JoinRequest, Listing,
    NetworkKey, SecurityFamily, WlanAccess, WlanDeviceRequest, WlanFrame, WlanKnownRecord,
    WlanNetworkRecord, WlanRequest, KNOWN_NETWORKS_MAX, WLAN_RADIOS_MAX,
};
use tairix_abi::{CapabilityId, Errno, Origin, CALL_TICKET_NONE};
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};
use tairix_sysconfig::{WirelessControl, WirelessPolicy, WORLD_ALPHA2};
use tairix_wlan::bss::{fold_networks, Bss};
use tairix_wlan::profile::{Known, Profile, ProfileError};
use tairix_wlan::sme::{Ctx, Purpose, Refused, Settings, Station, StationEvent};
use tairix_wlan::{MacAddress, Rng};

use crate::access::access_of;
use crate::events;
use crate::radio::{Adhoc, InFlight, Pending, Radio, Stage};
use crate::store::{self, Powers, Stored};

/// The kernel, as the service reaches it.
pub trait Io {
    /// Bind the event port of `slot`, [`EVENT_PORT_DEPTH`] events deep, and
    /// admit to it only the process serving the control channel `endpoint`,
    /// answering the port.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn open_port(&mut self, slot: u8, endpoint: u64) -> Result<u64, Errno>;
    /// Let the event port `port` go.
    fn close_port(&mut self, port: u64);
    /// Take the next event waiting at `port` into `frame`, without waiting,
    /// answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::WouldBlock`] while none is waiting; the kernel's refusal.
    fn recv_event(&mut self, port: u64, frame: &mut [u8]) -> Result<usize, Errno>;
    /// Post `request` to the control channel `endpoint`, answering the
    /// call's ticket.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: [`Errno::NotFound`] or [`Errno::BrokenPipe`]
    /// once the driver is gone.
    fn post(&mut self, endpoint: u64, request: &[u8]) -> Result<u64, Errno>;
    /// Withdraw the call `ticket` posted to `endpoint`.
    fn cancel(&mut self, endpoint: u64, ticket: u64);
    /// Reap the reply to the call `ticket` posted to `endpoint` into
    /// `reply`, without waiting, answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::WouldBlock`] while it is still owed; [`Errno::BrokenPipe`]
    /// once the driver is gone, which a reap of
    /// [`tairix_abi::CALL_TICKET_NONE`] asks without a call.
    fn reap(&mut self, endpoint: u64, ticket: u64, reply: &mut [u8]) -> Result<usize, Errno>;
    /// Replace the store with `document`.
    ///
    /// # Errors
    ///
    /// Why it could not be written.
    fn save(&mut self, document: &[u8]) -> Result<(), Errno>;
    /// Keep the store's damaged document aside, so the fresh one written in
    /// its place leaves it to be looked at.
    ///
    /// # Errors
    ///
    /// Why it could not be moved.
    fn set_aside(&mut self) -> Result<(), Errno>;
}

/// Turns one radio's pipeline takes at most before waiting again: a post the
/// kernel refuses at once is answered to the engine at once, and a bound
/// keeps a radio that refuses everything from holding the service.
const PUMP_TURNS: usize = 16;

/// A radio's channels, as the service's loop watches them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Watched {
    /// Its slot: the radio's place among the service's.
    pub slot: u8,
    /// Its control channel, whose replies the loop reaps.
    pub endpoint: u64,
    /// Its event port.
    pub port: u64,
    /// The ticket of the call it has in flight.
    pub ticket: Option<u64>,
}

/// Events one radio's driver may have queued at its port, a fail-closed bound
/// past which the driver holds the rest itself. It is also the most taken in
/// one wake: the wait set hands ready members out in turn, so a driver that
/// floods its port cannot hold the service.
pub const EVENT_PORT_DEPTH: usize = 32;

/// The octets of an RSN element a record carries: a station's own is 44 at
/// most, and one that is longer is recorded as far as this.
const RSNE_RECORDED: usize = 64;

/// Whether the store has been read.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum StoreState {
    /// Not yet: the volume it is on may not be there.
    Unread,
    /// Read, or begun afresh.
    Held,
}

/// What the service acts on while no policy is in force — the machine's
/// configuration unread, or refusing to be read: radios that only an
/// administrator changes, the world's regulatory domain, private addresses.
const UNSETTLED_POLICY: WirelessPolicy = WirelessPolicy {
    control: WirelessControl::Admin,
    country: WORLD_ALPHA2,
    private_address: true,
};

/// The wireless service.
pub struct Wland<L: Sink, R: Rng> {
    radios: Vec<Radio>,
    known: Known,
    powers: Powers,
    store: StoreState,
    policy: WirelessPolicy,
    lease: DisplayLease,
    rng: R,
    log: L,
    /// Each listing's moves not an engine's own, so [`Self::moves`] only
    /// grows.
    moved: WirelessMoves,
    /// The store holds less than the service: written by [`Self::flush`].
    dirty: bool,
    /// The last write failed, which was told; the next failure is not.
    write_failing: bool,
}

impl<L: Sink, R: Rng> Wland<L, R> {
    /// A service with no radio, nothing remembered until the store is read,
    /// and nothing but an administrator changing the radios until the
    /// machine's policy is in force.
    pub fn new(mut rng: R, log: L) -> Self {
        let fresh = Stored::fresh(&mut rng);
        Self {
            radios: Vec::new(),
            known: fresh.known,
            powers: Powers::default(),
            store: StoreState::Unread,
            policy: UNSETTLED_POLICY,
            lease: DisplayLease::UNHELD,
            rng,
            log,
            moved: WirelessMoves::default(),
            dirty: false,
            write_failing: false,
        }
    }

    /// The counts each listing a surface shows moves by. The networks listing
    /// marks what is remembered, so it moves with that too.
    #[must_use]
    pub fn moves(&self) -> WirelessMoves {
        let (radios, networks) = self.radios.iter().filter_map(Radio::station).fold(
            (self.moved.radios, self.moved.networks),
            |(radios, networks), station| {
                (
                    radios.wrapping_add(station.status_generation()),
                    networks.wrapping_add(station.networks_generation()),
                )
            },
        );
        WirelessMoves {
            radios,
            networks: networks.wrapping_add(self.moved.known),
            known: self.moved.known,
        }
    }

    /// Start every count past `held`'s, the counts the last instance left:
    /// a reader holding them reads every listing again.
    pub fn resume(&mut self, held: WirelessMoves) {
        let next = held.next();
        self.moved = WirelessMoves {
            radios: next.radios,
            networks: next.networks.wrapping_sub(next.known),
            known: next.known,
        };
    }

    /// The radios moved, or what a caller may do with them.
    fn radios_moved(&mut self) {
        self.moved.radios = self.moved.radios.wrapping_add(1);
    }

    /// What is remembered moved.
    fn known_moved(&mut self) {
        self.moved.known = self.moved.known.wrapping_add(1);
    }

    /// A radio's networks are listed afresh: under another name, or by
    /// another engine.
    fn networks_moved(&mut self) {
        self.moved.networks = self.moved.networks.wrapping_add(1);
    }

    /// A radio's engine goes: what it counted stays counted, so no listing's
    /// count moves back.
    fn fold(&mut self, station: Option<&Station>) {
        let (status, networks) = station.map_or((0, 0), |station| {
            (station.status_generation(), station.networks_generation())
        });
        self.moved.radios = self.moved.radios.wrapping_add(status).wrapping_add(1);
        self.moved.networks = self.moved.networks.wrapping_add(networks).wrapping_add(1);
    }

    /// Whether the store is still to be read.
    #[must_use]
    pub fn store_unread(&self) -> bool {
        self.store == StoreState::Unread
    }

    /// What the loop watches of each radio its driver still serves: a lost
    /// radio's channel has closed, and a closed channel's reply source is
    /// ready for good.
    pub fn watched(&self) -> impl Iterator<Item = Watched> + '_ {
        self.radios
            .iter()
            .filter(|radio| !radio.is_lost())
            .map(|radio| Watched {
                slot: radio.slot,
                endpoint: radio.endpoint,
                port: radio.port,
                ticket: radio.call.map(|call| call.ticket),
            })
    }

    /// When the soonest engine deadline falls.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.radios
            .iter()
            .filter_map(Radio::station)
            .filter_map(Station::next_deadline)
            .min()
    }

    /// The seat's display lease moved. Who is at the machine may have moved
    /// with it, and with that what each caller may do, so every client hears
    /// of it.
    pub fn set_lease(&mut self, lease: DisplayLease) {
        if lease != self.lease {
            self.lease = lease;
            self.radios_moved();
        }
    }

    /// Apply the machine's policy at `now`.
    pub fn set_policy(&mut self, io: &mut dyn Io, policy: WirelessPolicy, now: u64) {
        if policy == self.policy {
            return;
        }
        let country_moved = policy.country != self.policy.country;
        self.policy = policy;
        self.radios_moved();
        let country = Field {
            key: "country",
            value: FieldValue::Bytes(&self.policy.country),
        };
        self.record(
            events::POLICY_APPLIED,
            Level::Info,
            "wland: the machine's Wi-Fi policy applied",
            &[
                Field {
                    key: "control",
                    value: FieldValue::Str(policy.control.as_str()),
                },
                country,
            ],
        );
        if country_moved {
            for at in 0..self.radios.len() {
                if let Some(station) = self.radios[at].station_mut() {
                    station.set_country(policy.country);
                    self.pump(io, at, now);
                }
            }
        }
    }

    /// The store was read at `now`: `document` is what it held, [`None`] for
    /// none yet.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] when the store is already held.
    pub fn load(
        &mut self,
        io: &mut dyn Io,
        document: Option<&[u8]>,
        now: u64,
    ) -> Result<(), Errno> {
        if self.store == StoreState::Held {
            return Err(Errno::Busy);
        }
        let (stored, fresh) = match document.map(store::decode) {
            Some(Ok(stored)) => (stored, false),
            Some(Err(errno)) => {
                self.record(
                    events::STORE_DAMAGED,
                    Level::Error,
                    "wland: the store is damaged; set aside and begun afresh",
                    &[error(errno)],
                );
                if let Err(errno) = io.set_aside() {
                    // Writing over a document that could not be kept would
                    // lose it: hold nothing until it can be moved.
                    self.record(
                        events::STORE_WRITE_FAILED,
                        Level::Error,
                        "wland: the damaged store could not be set aside",
                        &[error(errno)],
                    );
                    return Err(errno);
                }
                (Stored::fresh(&mut self.rng), true)
            }
            None => (Stored::fresh(&mut self.rng), true),
        };
        self.known = stored.known;
        self.powers = stored.radios;
        self.store = StoreState::Held;
        self.known_moved();
        if fresh {
            self.store_changed();
        }
        for at in 0..self.radios.len() {
            let Some(permanent) = self.radios[at].info().map(|info| info.permanent) else {
                continue;
            };
            let on = self.power(permanent);
            let Self {
                radios, known, rng, ..
            } = self;
            let iface = radios[at].iface;
            if let Some(station) = radios[at].station_mut() {
                if station.status(iface).radio != on {
                    station.set_radio(on);
                }
                station.profiles_changed(&mut Ctx {
                    now_ns: now,
                    rng,
                    known,
                    adhoc: None,
                });
            }
            self.pump(io, at, now);
        }
        Ok(())
    }

    /// Answer `request` from `caller` at `now` into `reply`, answering the
    /// reply's length. The caller erases `request` afterwards: a join
    /// carries a passphrase.
    pub fn handle(
        &mut self,
        io: &mut dyn Io,
        caller: &Origin,
        request: &[u8],
        now: u64,
        reply: &mut [u8],
    ) -> usize {
        let answer = match WlanFrame::of(request) {
            Ok(WlanFrame::Device) => self.device_request(io, caller, request),
            Ok(WlanFrame::Request) => {
                return match WlanRequest::decode(request) {
                    Ok(decoded) => self.client_request(io, caller, &decoded, now, reply),
                    Err(errno) => write_status_reply(Err(errno), reply),
                };
            }
            Err(errno) => Err(errno),
        };
        write_status_reply(answer, reply)
    }

    /// The reply source of the radio in `slot` is ready at `now`: reap the
    /// reply to its call in flight into `buf`, or, with none, learn whether
    /// its channel has closed.
    pub fn on_reply_ready(&mut self, io: &mut dyn Io, slot: u8, buf: &mut [u8], now: u64) {
        let Some(at) = self.at_slot(slot).filter(|&at| !self.radios[at].is_lost()) else {
            return;
        };
        let endpoint = self.radios[at].endpoint;
        let Some(ticket) = self.radios[at].call.map(|call| call.ticket) else {
            // Nothing posted, so only a closed channel readies the source.
            match io.reap(endpoint, CALL_TICKET_NONE, &mut []) {
                Err(errno) if gone(errno) => self.lose(io, at, errno),
                _ => {}
            }
            return;
        };
        match io.reap(endpoint, ticket, buf) {
            Ok(len) => self.on_reply(io, at, Ok(&buf[..len]), now),
            Err(Errno::WouldBlock) => {}
            Err(errno) => self.on_reply(io, at, Err(errno), now),
        }
    }

    fn on_reply(&mut self, io: &mut dyn Io, at: usize, reply: Result<&[u8], Errno>, now: u64) {
        let Some(call) = self.radios[at].call.take() else {
            return;
        };
        let refused;
        let frame = match reply {
            Ok(frame) => frame,
            Err(errno) if gone(errno) => return self.lose(io, at, errno),
            Err(errno) => {
                refused = encode_status_reply(Err(errno));
                &refused[..]
            }
        };
        match call.pending {
            Pending::Info => self.on_info(io, at, frame),
            Pending::Attach => self.on_attach(io, at, frame, now),
            Pending::Engine(purpose) => {
                let Self {
                    radios, known, rng, ..
                } = self;
                let radio = &mut radios[at];
                let adhoc = radio.adhoc.as_ref().map(|adhoc| &adhoc.profile);
                if let Stage::Serving(station) = &mut radio.stage {
                    station.on_reply(
                        &mut Ctx {
                            now_ns: now,
                            rng,
                            known,
                            adhoc,
                        },
                        purpose,
                        frame,
                    );
                }
            }
        }
        self.pump(io, at, now);
    }

    /// Take the events waiting at radio `slot`'s port at `now`: at most
    /// [`EVENT_PORT_DEPTH`] of them.
    pub fn on_events_ready(&mut self, io: &mut dyn Io, slot: u8, now: u64) {
        let mut frame = [0u8; WLAN_EVENT_MAX];
        for _ in 0..EVENT_PORT_DEPTH {
            let Some(port) = self
                .watched()
                .find(|watched| watched.slot == slot)
                .map(|watched| watched.port)
            else {
                return;
            };
            let Ok(len) = io.recv_event(port, &mut frame) else {
                return;
            };
            self.on_event(io, slot, &frame[..len.min(frame.len())], now);
        }
    }

    /// An event the radio in `slot` posted, at `now`.
    pub fn on_event(&mut self, io: &mut dyn Io, slot: u8, frame: &[u8], now: u64) {
        let Some(at) = self.at_slot(slot) else {
            return;
        };
        let Ok(event) = WlanEvent::decode(frame) else {
            return;
        };
        let Self {
            radios, known, rng, ..
        } = self;
        let radio = &mut radios[at];
        let adhoc = radio.adhoc.as_ref().map(|adhoc| &adhoc.profile);
        let Stage::Serving(station) = &mut radio.stage else {
            return;
        };
        station.on_event(
            &mut Ctx {
                now_ns: now,
                rng,
                known,
                adhoc,
            },
            &event,
        );
        self.pump(io, at, now);
    }

    /// The clock reached [`Self::next_deadline`] at `now`.
    pub fn on_timer(&mut self, io: &mut dyn Io, now: u64) {
        for at in 0..self.radios.len() {
            let Self {
                radios, known, rng, ..
            } = self;
            let radio = &mut radios[at];
            let adhoc = radio.adhoc.as_ref().map(|adhoc| &adhoc.profile);
            let Stage::Serving(station) = &mut radio.stage else {
                continue;
            };
            if station.next_deadline().is_some_and(|at| at <= now) {
                station.on_timer(&mut Ctx {
                    now_ns: now,
                    rng,
                    known,
                    adhoc,
                });
                self.pump(io, at, now);
            }
        }
    }

    fn at_slot(&self, slot: u8) -> Option<usize> {
        self.radios.iter().position(|radio| radio.slot == slot)
    }

    fn at_iface(&self, iface: &IfName) -> Option<usize> {
        self.radios.iter().position(|radio| radio.iface == *iface)
    }

    fn power(&self, permanent: MacAddress) -> bool {
        self.powers.get(permanent).unwrap_or(true)
    }

    fn device_request(
        &mut self,
        io: &mut dyn Io,
        caller: &Origin,
        request: &[u8],
    ) -> Result<(), Errno> {
        if !caller.capabilities().holds_cap(CapabilityId::NET_ADMIN) {
            self.refused(caller, "device", Errno::PermissionDenied);
            return Err(Errno::PermissionDenied);
        }
        match WlanDeviceRequest::decode(request)? {
            WlanDeviceRequest::Bind {
                endpoint,
                iface,
                channel,
            } => self.bind(io, endpoint, iface, channel),
            WlanDeviceRequest::Unbind { channel } => {
                let at = self
                    .radios
                    .iter()
                    .position(|radio| radio.channel == channel)
                    .ok_or(Errno::NotFound)?;
                let iface = self.radios[at].iface;
                self.drop_radio(io, at);
                self.record(
                    events::DEVICE_UNBOUND,
                    Level::Info,
                    "wland: a radio left",
                    &[iface_field(&iface)],
                );
                Ok(())
            }
        }
    }

    fn bind(
        &mut self,
        io: &mut dyn Io,
        endpoint: u64,
        iface: IfName,
        channel: u32,
    ) -> Result<(), Errno> {
        if let Some(at) = self
            .radios
            .iter()
            .position(|radio| radio.channel == channel)
        {
            if self.radios[at].iface != iface {
                if self.at_iface(&iface).is_some() {
                    return Err(Errno::AlreadyExists);
                }
                self.radios[at].iface = iface;
                self.radios_moved();
                self.networks_moved();
            }
            return Ok(());
        }
        if let Some(at) = self.at_iface(&iface) {
            // The radio's driver restarted: its new channel replaces the old.
            self.drop_radio(io, at);
        }
        if self.radios.len() >= WLAN_RADIOS_MAX {
            return Err(Errno::NoSpace);
        }
        let slot = (0..WLAN_NOTIFY_SLOTS)
            .filter_map(|slot| u8::try_from(slot).ok())
            .find(|slot| self.radios.iter().all(|radio| radio.slot != *slot))
            .ok_or(Errno::NoSpace)?;
        self.radios.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let port = io.open_port(slot, endpoint)?;
        self.radios.push(Radio {
            iface,
            channel,
            endpoint,
            slot,
            port,
            stage: Stage::Probing,
            call: None,
            adhoc: None,
        });
        self.radios_moved();
        self.record(
            events::DEVICE_BOUND,
            Level::Info,
            "wland: a radio was handed over",
            &[
                iface_field(&iface),
                Field {
                    key: "channel",
                    value: FieldValue::UnsignedInt(u64::from(channel)),
                },
            ],
        );
        let at = self.radios.len() - 1;
        self.post_setup(io, at, &WlanChannelRequest::Info, Pending::Info);
        Ok(())
    }

    /// Post one of the calls that come before a radio's engine.
    fn post_setup(
        &mut self,
        io: &mut dyn Io,
        at: usize,
        request: &WlanChannelRequest<'_>,
        pending: Pending,
    ) {
        let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
        let posted = request
            .encode(&mut frame)
            .and_then(|len| io.post(self.radios[at].endpoint, &frame[..len]));
        match posted {
            Ok(ticket) => self.radios[at].call = Some(InFlight { ticket, pending }),
            Err(errno) => self.lose(io, at, errno),
        }
    }

    fn on_info(&mut self, io: &mut dyn Io, at: usize, frame: &[u8]) {
        match DeviceInfo::decode_reply(frame) {
            Ok(info) => {
                let port = self.radios[at].port;
                self.radios[at].stage = Stage::Attaching(Box::new(info));
                self.post_setup(
                    io,
                    at,
                    &WlanChannelRequest::Attach {
                        notify_endpoint: port,
                    },
                    Pending::Attach,
                );
            }
            Err(errno) => self.lose(io, at, errno),
        }
    }

    fn on_attach(&mut self, io: &mut dyn Io, at: usize, frame: &[u8], now: u64) {
        if let Err(errno) = tairix_abi::reply::decode_status_reply(frame) {
            return self.lose(io, at, errno);
        }
        let Stage::Attaching(info) = &self.radios[at].stage else {
            return;
        };
        let info = **info;
        let settings = Settings {
            radio: self.power(info.permanent),
            country: self.policy.country,
        };
        let Self {
            radios, known, rng, ..
        } = self;
        let station = Station::new(
            info,
            settings,
            &mut Ctx {
                now_ns: now,
                rng,
                known,
                adhoc: None,
            },
        );
        radios[at].stage = Stage::Serving(Box::new(station));
        self.radios_moved();
        self.networks_moved();
    }

    /// The radio at `at` will not be driven again: its driver refused it or
    /// is gone. The device manager hands over the channel of the driver that
    /// replaces it.
    /// Let the radio in `slot` go for `errno`: its driver may live on, but
    /// the service cannot serve it.
    pub fn lose_radio(&mut self, io: &mut dyn Io, slot: u8, errno: Errno) {
        if let Some(at) = self.at_slot(slot) {
            self.lose(io, at, errno);
        }
    }

    fn lose(&mut self, io: &mut dyn Io, at: usize, errno: Errno) {
        let radio = &mut self.radios[at];
        if let Some(call) = radio.call.take() {
            io.cancel(radio.endpoint, call.ticket);
        }
        radio.adhoc = None;
        let iface = radio.iface;
        let stage = core::mem::replace(&mut radio.stage, Stage::Lost);
        let station = match &stage {
            Stage::Serving(station) => Some(&**station),
            _ => None,
        };
        self.fold(station);
        self.record(
            events::DEVICE_LOST,
            Level::Warn,
            "wland: a radio's driver refused it or stopped answering",
            &[iface_field(&iface), error(errno)],
        );
    }

    fn drop_radio(&mut self, io: &mut dyn Io, at: usize) {
        let radio = self.radios.remove(at);
        if let Some(call) = radio.call {
            io.cancel(radio.endpoint, call.ticket);
        }
        io.close_port(radio.port);
        self.fold(radio.station());
    }

    /// Post the next call the radio at `at` owes and act on what its engine
    /// says, until it waits on a reply or has nothing to say.
    fn pump(&mut self, io: &mut dyn Io, at: usize, now: u64) {
        for _ in 0..PUMP_TURNS {
            while let Some(event) = self.radios[at].station_mut().and_then(Station::next_event) {
                self.on_station_event(at, event);
            }
            let radio = &mut self.radios[at];
            radio.settle_adhoc();
            if radio.call.is_some() {
                return;
            }
            let Some(call) = radio.station_mut().and_then(Station::next_call) else {
                return;
            };
            match io.post(radio.endpoint, call.frame()) {
                Ok(ticket) => {
                    radio.call = Some(InFlight {
                        ticket,
                        pending: Pending::Engine(call.purpose()),
                    });
                }
                Err(errno) if gone(errno) => return self.lose(io, at, errno),
                Err(errno) => self.refuse_call(at, call.purpose(), errno, now),
            }
        }
    }

    /// Answer the engine of the radio at `at` the refusal of its call for
    /// `purpose`, as its driver would have.
    fn refuse_call(&mut self, at: usize, purpose: Purpose, errno: Errno, now: u64) {
        let Self {
            radios, known, rng, ..
        } = self;
        let radio = &mut radios[at];
        let adhoc = radio.adhoc.as_ref().map(|adhoc| &adhoc.profile);
        if let Stage::Serving(station) = &mut radio.stage {
            station.on_reply(
                &mut Ctx {
                    now_ns: now,
                    rng,
                    known,
                    adhoc,
                },
                purpose,
                &encode_status_reply(Err(errno)),
            );
        }
    }

    fn on_station_event(&mut self, at: usize, event: StationEvent) {
        let iface = self.radios[at].iface;
        match event {
            StationEvent::Connected {
                join,
                network,
                bssid,
                roam,
                ..
            } => {
                let saved = self.radios[at]
                    .adhoc
                    .take_if(|adhoc| adhoc.join == join && adhoc.save);
                if let Some(Adhoc { profile, .. }) = saved {
                    self.remember(profile);
                }
                self.record(
                    events::CONNECTED,
                    Level::Info,
                    "wland: joined a network",
                    &[
                        iface_field(&iface),
                        ssid_field(&network),
                        Field {
                            key: "bssid",
                            value: FieldValue::Bytes(bssid.as_octets()),
                        },
                        flag("roam", roam),
                    ],
                );
            }
            StationEvent::JoinFailed {
                join,
                network,
                failure,
                code,
            } => {
                let _ = self.radios[at].adhoc.take_if(|adhoc| adhoc.join == join);
                self.join_failed(&iface, &network, failure, code);
            }
            StationEvent::Disconnected {
                network,
                reason,
                by_peer,
                requested,
                ..
            } => self.record(
                events::DISCONNECTED,
                Level::Info,
                "wland: left a network",
                &[
                    iface_field(&iface),
                    ssid_field(&network),
                    count("reason", reason),
                    flag("by_peer", by_peer),
                    flag("requested", requested),
                ],
            ),
            StationEvent::Wpa3Only { network } => self.transition_ended(at, network),
            StationEvent::RequestRewritten {
                network,
                asked,
                sent,
            } => self.record(
                events::REQUEST_REWRITTEN,
                Level::Info,
                "wland: a radio asked to associate with an RSN element of its own",
                &[
                    iface_field(&iface),
                    ssid_field(&network),
                    rsne_field("asked", &asked),
                    rsne_field("sent", &sent),
                ],
            ),
            StationEvent::DeviceFault { code } => self.record(
                events::DEVICE_FAULT,
                Level::Error,
                "wland: a radio failed",
                &[iface_field(&iface), count("code", code)],
            ),
            StationEvent::SettingRefused { errno, .. } => self.record(
                events::SETTING_REFUSED,
                Level::Warn,
                "wland: a radio refused a setting",
                &[iface_field(&iface), error(errno)],
            ),
        }
    }

    /// `network`'s access points, joined on the radio at `at`, ended WPA3
    /// transition.
    fn transition_ended(&mut self, at: usize, network: NetworkKey) {
        // A join to remember carries it to the store.
        if let Some(adhoc) = self.radios[at]
            .adhoc
            .as_mut()
            .filter(|adhoc| *adhoc.profile.network() == network)
        {
            adhoc.profile.wpa3_only = true;
        }
        // Every handshake with the network says so again.
        let Some(profile) = self
            .known
            .get_mut(&network)
            .filter(|profile| !profile.wpa3_only)
        else {
            return;
        };
        profile.wpa3_only = true;
        self.known_moved();
        self.store_changed();
        self.record(
            events::WPA3_ONLY,
            Level::Info,
            "wland: a network is WPA3 alone from now on",
            &[ssid_field(&network)],
        );
    }

    fn join_failed(&self, iface: &IfName, network: &NetworkKey, failure: JoinFailure, code: u16) {
        let (id, message) = if failure == JoinFailure::WrongPassphrase {
            (
                events::CREDENTIAL_FAILED,
                "wland: a join failed on its passphrase",
            )
        } else {
            (events::JOIN_FAILED, "wland: a join failed")
        };
        self.record(
            id,
            Level::Info,
            message,
            &[
                iface_field(iface),
                ssid_field(network),
                count("failure", u16::from(failure as u8)),
                count("code", code),
            ],
        );
    }

    /// Keep `profile`, which a join proved, in place of any profile of its
    /// network.
    fn remember(&mut self, mut profile: Profile) {
        let network = *profile.network();
        // A network that ended transition never takes a PSK again.
        profile.wpa3_only |= self
            .known
            .get(&network)
            .is_some_and(|stored| stored.wpa3_only);
        if self.known.insert(profile).is_err() {
            self.record(
                events::STORE_WRITE_FAILED,
                Level::Warn,
                "wland: a joined network could not be remembered: the store is full",
                &[ssid_field(&network)],
            );
            return;
        }
        self.known_moved();
        self.store_changed();
        for radio in &mut self.radios {
            if let Some(station) = radio.station_mut() {
                station.credential_changed(&network);
            }
        }
    }

    /// What the store holds changed: it is written once the request or event
    /// in hand has been answered.
    fn store_changed(&mut self) {
        self.dirty = self.store == StoreState::Held;
    }

    /// Write the store if it holds less than the service: after the reply,
    /// so no caller waits on the disk, and once however many changes a wake
    /// made. A write that fails is tried again at the next.
    pub fn flush(&mut self, io: &mut dyn Io) {
        if !self.dirty {
            return;
        }
        let saved =
            store::encode(&self.known, &self.powers).and_then(|document| io.save(&document));
        match saved {
            Ok(()) => {
                self.dirty = false;
                self.write_failing = false;
            }
            Err(errno) if !self.write_failing => {
                self.write_failing = true;
                self.record(
                    events::STORE_WRITE_FAILED,
                    Level::Error,
                    "wland: the store could not be written",
                    &[error(errno)],
                );
            }
            Err(_) => {}
        }
    }

    fn client_request(
        &mut self,
        io: &mut dyn Io,
        caller: &Origin,
        request: &WlanRequest<'_>,
        now: u64,
        reply: &mut [u8],
    ) -> usize {
        let access = access_of(caller, self.lease, self.policy.control);
        let needed = match request {
            WlanRequest::Access => {
                let frame = encode_access_reply(access);
                reply[..frame.len()].copy_from_slice(&frame);
                return frame.len();
            }
            WlanRequest::Interfaces
            | WlanRequest::Status { .. }
            | WlanRequest::Networks { .. }
            | WlanRequest::Known => WlanAccess::Read,
            _ => WlanAccess::Control,
        };
        if let Err(errno) = access.admits(needed) {
            self.refused(caller, op_name(request), errno);
            return write_status_reply(Err(errno), reply);
        }
        if needs_store(request) && self.store == StoreState::Unread {
            return write_status_reply(Err(Errno::Busy), reply);
        }
        if needed == WlanAccess::Read {
            return self.read(request, reply);
        }
        let answer = match *request {
            WlanRequest::Join(join) => {
                let outcome = self.join(io, &join, now);
                self.record_join(caller, &join, outcome);
                let frame = encode_join_reply(outcome);
                reply[..frame.len()].copy_from_slice(&frame);
                return frame.len();
            }
            WlanRequest::Scan { iface } => self.drive(io, &iface, now, |station, ctx| {
                station.scan(ctx).map_err(refusal)
            }),
            WlanRequest::Disconnect { iface } => self.drive(io, &iface, now, |station, ctx| {
                station.disconnect(ctx);
                Ok(())
            }),
            WlanRequest::SetRadio { iface, on } => self.set_radio(io, &iface, on, now),
            WlanRequest::Forget { network } => self.forget(io, caller, &network, now),
            WlanRequest::SetAutojoin { network, on } => self.change(io, &network, now, |profile| {
                core::mem::replace(&mut profile.autojoin, on) != on
            }),
            WlanRequest::SetPrivate { network, on } => self.change(io, &network, now, |profile| {
                core::mem::replace(&mut profile.private, on) != on
            }),
            WlanRequest::Access
            | WlanRequest::Interfaces
            | WlanRequest::Status { .. }
            | WlanRequest::Networks { .. }
            | WlanRequest::Known => Err(Errno::OutOfRange),
        };
        write_status_reply(answer, reply)
    }

    /// Answer a request that reads.
    fn read(&self, request: &WlanRequest<'_>, reply: &mut [u8]) -> usize {
        match *request {
            WlanRequest::Interfaces => listing(
                self.radios.iter().map(|radio| radio.record().to_le_bytes()),
                Listing::INTERFACES,
                reply,
            ),
            WlanRequest::Status { iface } => match self.at_iface(&iface) {
                Some(at) => {
                    let frame = self.radios[at].status().encode_reply();
                    reply[..frame.len()].copy_from_slice(&frame);
                    frame.len()
                }
                None => write_status_reply(Err(Errno::NotFound), reply),
            },
            WlanRequest::Networks { iface } => {
                let Some(at) = self.at_iface(&iface) else {
                    return write_status_reply(Err(Errno::NotFound), reply);
                };
                let networks = self.radios[at].station().map_or_else(Vec::new, |station| {
                    fold_networks(
                        station.bsses(),
                        |key| self.known.get(key).is_some(),
                        station.connected(),
                    )
                });
                listing(
                    networks.iter().map(WlanNetworkRecord::to_le_bytes),
                    Listing::NETWORKS,
                    reply,
                )
            }
            WlanRequest::Known => listing(
                self.known.iter().map(|profile| {
                    WlanKnownRecord {
                        network: *profile.network(),
                        autojoin: profile.autojoin,
                        hidden: profile.hidden,
                        private: profile.private,
                    }
                    .to_le_bytes()
                }),
                Listing::KNOWN,
                reply,
            ),
            _ => write_status_reply(Err(Errno::OutOfRange), reply),
        }
    }

    /// Drive the engine of the radio named `iface` with `act` at `now`.
    fn drive(
        &mut self,
        io: &mut dyn Io,
        iface: &IfName,
        now: u64,
        act: impl FnOnce(&mut Station, &mut Ctx<'_>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let at = self.at_iface(iface).ok_or(Errno::NotFound)?;
        let Self {
            radios, known, rng, ..
        } = self;
        let radio = &mut radios[at];
        let adhoc = radio.adhoc.as_ref().map(|adhoc| &adhoc.profile);
        let station = match &mut radio.stage {
            Stage::Serving(station) => station,
            Stage::Probing | Stage::Attaching(_) => return Err(Errno::Busy),
            Stage::Lost => return Err(Errno::DeviceFault),
        };
        let acted = act(
            station,
            &mut Ctx {
                now_ns: now,
                rng,
                known,
                adhoc,
            },
        );
        self.pump(io, at, now);
        acted
    }

    /// Join as `request` asks, changing nothing remembered unless the engine
    /// takes the join.
    fn join(&mut self, io: &mut dyn Io, request: &JoinRequest<'_>, now: u64) -> Result<u32, Errno> {
        let at = self.at_iface(&request.iface).ok_or(Errno::NotFound)?;
        let flags = request.flags;
        let save = flags.contains(JoinFlags::SAVE);
        let hidden = flags.contains(JoinFlags::HIDDEN);
        let passphrase = request.passphrase.expose().as_bytes();
        let stored = self.known.get(&request.network);
        let known = stored.is_some();
        let adhoc = if passphrase.is_empty() && known {
            None
        } else {
            let refused = |refused| match refused {
                ProfileError::Passphrase if request.network.family == SecurityFamily::Open => {
                    Errno::OutOfRange
                }
                ProfileError::Passphrase | ProfileError::Full => Errno::LengthOutOfRange,
            };
            // A passphrase given for a remembered network changes the
            // passphrase alone.
            let profile = if let Some(stored) = stored {
                let mut profile = stored.with_passphrase(passphrase).map_err(refused)?;
                profile.hidden |= hidden;
                profile.private = flags.private().unwrap_or(profile.private);
                profile
            } else {
                if save && self.known.len() >= KNOWN_NETWORKS_MAX {
                    return Err(Errno::NoSpace);
                }
                let mut profile = Profile::new(request.network, passphrase).map_err(refused)?;
                profile.autojoin = flags.contains(JoinFlags::AUTOJOIN);
                profile.hidden = hidden;
                profile.private = flags.private().unwrap_or(self.policy.private_address);
                profile
            };
            Some(profile)
        };
        // A remembered network's own address rule, changed for this join and
        // kept only once the engine takes it: its join target reads it.
        let readdressed = match (&adhoc, flags.private(), save) {
            (None, Some(private), true) => self
                .known
                .get_mut(&request.network)
                .map(|profile| core::mem::replace(&mut profile.private, private)),
            _ => None,
        };
        let Self {
            radios, known, rng, ..
        } = self;
        let radio = &mut radios[at];
        let joined = match &mut radio.stage {
            Stage::Serving(station)
                if passphrase.is_empty()
                    || admitted(station.bsses(), &request.network, passphrase) =>
            {
                station
                    .join(
                        &mut Ctx {
                            now_ns: now,
                            rng,
                            known,
                            adhoc: adhoc.as_ref(),
                        },
                        request.network,
                        hidden,
                    )
                    .map_err(refusal)
            }
            Stage::Serving(_) => Err(Errno::LengthOutOfRange),
            Stage::Probing | Stage::Attaching(_) => Err(Errno::Busy),
            Stage::Lost => Err(Errno::DeviceFault),
        };
        let joined = match joined {
            Ok(joined) => joined,
            Err(errno) => {
                if let (Some(previous), Some(profile)) =
                    (readdressed, self.known.get_mut(&request.network))
                {
                    profile.private = previous;
                }
                return Err(errno);
            }
        };
        if readdressed.is_some_and(|previous| Some(previous) != flags.private()) {
            self.known_moved();
            self.store_changed();
        }
        self.radios[at].adhoc = adhoc.map(|profile| Adhoc {
            join: joined,
            profile,
            save,
        });
        self.pump(io, at, now);
        Ok(joined)
    }

    /// Audit a join `caller` asked for, with what came of it.
    fn record_join(&self, caller: &Origin, request: &JoinRequest<'_>, outcome: Result<u32, Errno>) {
        let [iface, ssid, uid] = [
            iface_field(&request.iface),
            ssid_field(&request.network),
            Field {
                key: "uid",
                value: FieldValue::UnsignedInt(u64::from(caller.uid())),
            },
        ];
        let message = "wland: a join was asked for";
        match outcome {
            Ok(_) => self.record(
                events::JOIN_REQUESTED,
                Level::Info,
                message,
                &[iface, ssid, uid],
            ),
            Err(errno) => self.record(
                events::JOIN_REQUESTED,
                Level::Info,
                message,
                &[iface, ssid, uid, error(errno)],
            ),
        }
    }

    fn set_radio(
        &mut self,
        io: &mut dyn Io,
        iface: &IfName,
        on: bool,
        now: u64,
    ) -> Result<(), Errno> {
        let at = self.at_iface(iface).ok_or(Errno::NotFound)?;
        let permanent = self.radios[at].info().map(|info| info.permanent);
        self.drive(io, iface, now, |station, _| {
            station.set_radio(on);
            Ok(())
        })?;
        if permanent.is_some_and(|permanent| self.powers.set(permanent, on)) {
            self.radios_moved();
            self.store_changed();
        }
        Ok(())
    }

    fn forget(
        &mut self,
        io: &mut dyn Io,
        caller: &Origin,
        network: &NetworkKey,
        now: u64,
    ) -> Result<(), Errno> {
        self.known.remove(network).ok_or(Errno::NotFound)?;
        self.known_moved();
        self.store_changed();
        self.record(
            events::FORGOTTEN,
            Level::Info,
            "wland: a network was forgotten",
            &[
                ssid_field(network),
                Field {
                    key: "uid",
                    value: FieldValue::UnsignedInt(u64::from(caller.uid())),
                },
            ],
        );
        for at in 0..self.radios.len() {
            let Self {
                radios, known, rng, ..
            } = self;
            if let Some(station) = radios[at].station_mut() {
                station.forget(
                    &mut Ctx {
                        now_ns: now,
                        rng,
                        known,
                        adhoc: None,
                    },
                    network,
                );
                self.pump(io, at, now);
            }
        }
        Ok(())
    }

    /// Change the remembered `network`'s settings with `edit`.
    fn change(
        &mut self,
        io: &mut dyn Io,
        network: &NetworkKey,
        now: u64,
        edit: impl FnOnce(&mut Profile) -> bool,
    ) -> Result<(), Errno> {
        if !edit(self.known.get_mut(network).ok_or(Errno::NotFound)?) {
            return Ok(());
        }
        self.known_moved();
        self.store_changed();
        for at in 0..self.radios.len() {
            let Self {
                radios, known, rng, ..
            } = self;
            if let Some(station) = radios[at].station_mut() {
                station.profiles_changed(&mut Ctx {
                    now_ns: now,
                    rng,
                    known,
                    adhoc: None,
                });
                self.pump(io, at, now);
            }
        }
        Ok(())
    }

    fn refused(&self, caller: &Origin, op: &'static str, errno: Errno) {
        self.record(
            events::REQUEST_REFUSED,
            Level::Warn,
            "wland: a request was refused for who asked",
            &[
                Field {
                    key: "uid",
                    value: FieldValue::UnsignedInt(u64::from(caller.uid())),
                },
                Field {
                    key: "op",
                    value: FieldValue::Str(op),
                },
                error(errno),
            ],
        );
    }

    fn record(&self, id: EventId, level: Level, message: &'static str, fields: &[Field<'_>]) {
        log(
            &self.log,
            &Event {
                level,
                id,
                message,
                fields,
            },
        );
    }
}

/// Whether some BSS of `network` the radio last saw can use `passphrase`, or
/// it saw none, so a network out of sight is still looked for.
fn admitted(bsses: &[Bss], network: &NetworkKey, passphrase: &[u8]) -> bool {
    let mut seen = bsses
        .iter()
        .filter(|bss| bss.network().as_ref() == Some(network))
        .peekable();
    seen.peek().is_none() || seen.any(|bss| bss.security.admits(passphrase))
}

/// Whether a call's failure means its driver is gone.
const fn gone(errno: Errno) -> bool {
    matches!(errno, Errno::NotFound | Errno::BrokenPipe)
}

/// The refusal a command the engine turned down is answered with.
const fn refusal(refused: Refused) -> Errno {
    match refused {
        Refused::RadioOff => Errno::DeviceOffline,
        Refused::Faulted => Errno::DeviceFault,
    }
}

/// Encode the whole listing of `records` as `shape` bounds it; one past the
/// bound is answered as the refusal it is, never cut short.
fn listing<const N: usize>(
    records: impl Iterator<Item = [u8; N]>,
    shape: Listing,
    reply: &mut [u8],
) -> usize {
    encode_page_reply_from(records, shape.most, reply)
        .unwrap_or_else(|errno| write_status_reply(Err(errno), reply))
}

/// Whether `request` reads or changes what the store holds: until the store is
/// read it would be answered from nothing remembered, or a join keyed with a
/// private-address secret not the installation's.
fn needs_store(request: &WlanRequest<'_>) -> bool {
    match request {
        WlanRequest::Join(_)
        | WlanRequest::Known
        | WlanRequest::Forget { .. }
        | WlanRequest::SetAutojoin { .. }
        | WlanRequest::SetPrivate { .. }
        | WlanRequest::SetRadio { .. } => true,
        WlanRequest::Access
        | WlanRequest::Interfaces
        | WlanRequest::Status { .. }
        | WlanRequest::Scan { .. }
        | WlanRequest::Networks { .. }
        | WlanRequest::Disconnect { .. } => false,
    }
}

const fn op_name(request: &WlanRequest<'_>) -> &'static str {
    match request {
        WlanRequest::Access => "access",
        WlanRequest::Interfaces => "interfaces",
        WlanRequest::Status { .. } => "status",
        WlanRequest::Scan { .. } => "scan",
        WlanRequest::Networks { .. } => "networks",
        WlanRequest::Join(_) => "join",
        WlanRequest::Disconnect { .. } => "disconnect",
        WlanRequest::Known => "known",
        WlanRequest::Forget { .. } => "forget",
        WlanRequest::SetAutojoin { .. } => "autojoin",
        WlanRequest::SetPrivate { .. } => "private",
        WlanRequest::SetRadio { .. } => "radio",
    }
}

fn iface_field(iface: &IfName) -> Field<'_> {
    Field {
        key: "iface",
        value: FieldValue::Str(tairix_abi::net_ipc::if_name_str(iface)),
    }
}

fn ssid_field(network: &NetworkKey) -> Field<'_> {
    Field {
        key: "ssid",
        value: FieldValue::Bytes(network.ssid.as_bytes()),
    }
}

/// `rsne`, whole for any element a station sends.
fn rsne_field<'a>(key: &'static str, rsne: &'a [u8]) -> Field<'a> {
    Field {
        key,
        value: FieldValue::Bytes(&rsne[..rsne.len().min(RSNE_RECORDED)]),
    }
}

const fn flag(key: &'static str, set: bool) -> Field<'static> {
    Field {
        key,
        value: FieldValue::Bool(set),
    }
}

fn count(key: &'static str, value: u16) -> Field<'static> {
    Field {
        key,
        value: FieldValue::UnsignedInt(u64::from(value)),
    }
}

const fn error(errno: Errno) -> Field<'static> {
    Field {
        key: "error",
        value: FieldValue::Error(errno),
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
