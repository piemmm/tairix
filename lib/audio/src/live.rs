//! The live `audio-v1` transport and a stream over its shared ring: the one
//! syscall-backed piece of this crate, built only for a freestanding program
//! (feature `rt`).
//!
//! A stream's notify mailbox is derived by the service from the caller's
//! attested pid and handed back in the grant, so it is bound here only once a
//! grant names it, and admitted to the audio service alone: nobody else may
//! forge a stream's state into it. The service hands a closed stream's slot to
//! the next stream, so a mailbox is let go when its stream closes: the next
//! stream binds it afresh, on whichever transport opens it, and reads nothing
//! the closed one left. Each stream reads its own mailbox, so one process may
//! hold several streams at once.

use alloc::vec::Vec;

use tairix_abi::audio::{
    AudioNotify, OpenParams, StreamGrant, StreamRole, StreamState, Tenancy, AUDIO_ENDPOINT,
    AUDIO_NOTIFY_LEN,
};
use tairix_abi::driver::audio::{ChannelMap, Frames, Rate, SampleFormat, StreamDirection};
use tairix_abi::driver::audio_ring::{PcmGeometry, PcmRing};
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::{Errno, Notice, NoticeTopic, ORIGIN_WIRE_LEN};
use tairix_rt::shm::SharedRegion;

use crate::backlog::Backlog;
use crate::stream::{AudioTransport, OpenFailure, StreamClient, Written};

/// Notifications a stream's mailbox holds from the service, its one sender,
/// before the service holds its next until this client drains: well past the
/// periods a client can fall behind by before its next wake drains them all.
const NOTIFY_CAPACITY: usize = 64;

/// The wait-set token the blocking wait parks on its mailbox under.
const NOTIFY_TOKEN: u64 = 1;

/// The audio service's rendezvous, and the mailboxes its streams'
/// notifications arrive in.
pub struct RtAudio {
    /// The mailboxes this process has bound, each admitted to the service.
    bound: Vec<u64>,
    /// The wait-set the blocking wait parks on.
    parked: Option<u64>,
    /// The mailbox that wait-set watches.
    watching: Option<u64>,
}

impl Default for RtAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl RtAudio {
    /// A transport with no stream yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bound: Vec::new(),
            parked: None,
            watching: None,
        }
    }

    /// Take the mailbox `grant` names for the stream's notifications.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to bind the mailbox or to admit the service to
    /// it, or [`Errno::OutOfMemory`] recording it.
    pub fn adopt(&mut self, grant: &StreamGrant) -> Result<(), Errno> {
        let port = grant.notify_endpoint;
        if !self.bound.contains(&port) {
            self.bound.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
            let bound = tairix_rt::port_bind(port, AUDIO_NOTIFY_LEN, NOTIFY_CAPACITY);
            if bound < 0 {
                return Err(Errno::from_syscall(bound));
            }
            tairix_rt::port_admit(port, AUDIO_ENDPOINT)?;
            self.bound.push(port);
        }
        Ok(())
    }

    /// Let go of `mailbox`, bound for a stream now closed, and anything still
    /// waiting in it; one this transport did not bind is left alone.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to unbind it.
    pub fn release(&mut self, mailbox: u64) -> Result<(), Errno> {
        let Some(at) = self.bound.iter().position(|&port| port == mailbox) else {
            return Ok(());
        };
        self.bound.swap_remove(at);
        if self.watching == Some(mailbox) {
            self.watching = None;
            if let Some(set) = self.parked {
                let _ = watch(set, WaitSetOp::Del, mailbox, NOTIFY_TOKEN);
            }
        }
        tairix_rt::port_unbind(mailbox)
    }

    /// `mailbox`, refused unless this transport bound it for a stream.
    fn bound(&self, mailbox: u64) -> Result<u64, Errno> {
        if self.bound.contains(&mailbox) {
            Ok(mailbox)
        } else {
            Err(Errno::NotConnected)
        }
    }

    /// The wait-set the blocking wait parks on, watching `port`.
    fn wait_set(&mut self, port: u64) -> Result<u64, Errno> {
        let set = if let Some(set) = self.parked {
            set
        } else {
            let created = tairix_rt::waitset_create();
            let set = Errno::syscall_result(created)?;
            self.parked = Some(set);
            set
        };
        if self.watching == Some(port) {
            return Ok(set);
        }
        // A mailbox left watched would wake every wait on what it holds.
        if let Some(old) = self.watching.take() {
            watch(set, WaitSetOp::Del, old, NOTIFY_TOKEN)?;
        }
        watch(set, WaitSetOp::Add, port, NOTIFY_TOKEN)?;
        self.watching = Some(port);
        Ok(set)
    }
}

/// Add `port` to wait-set `set` under `token`, or take it out.
fn watch(set: u64, op: WaitSetOp, port: u64, token: u64) -> Result<(), Errno> {
    match tairix_rt::waitset_ctl(set, op, WaitSourceKind::Port, port, token) {
        0 => Ok(()),
        refused => Err(Errno::from_syscall(refused)),
    }
}

impl AudioTransport for RtAudio {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        tairix_rt::ipc_call(AUDIO_ENDPOINT, request, reply).map_err(Errno::from_syscall)
    }

    fn wait_notify(&mut self, mailbox: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let port = self.bound(mailbox)?;
        loop {
            if let Some(len) = self.try_notify(port, out)? {
                return Ok(len);
            }
            let set = self.wait_set(port)?;
            let mut token = 0;
            let parked = tairix_rt::waitset_wait(set, u64::MAX, &mut token);
            if parked != 0 {
                return Err(Errno::from_syscall(parked));
            }
        }
    }

    fn try_notify(&mut self, mailbox: u64, out: &mut [u8]) -> Result<Option<usize>, Errno> {
        let port = self.bound(mailbox)?;
        let mut from = [0u8; ORIGIN_WIRE_LEN];
        match tairix_rt::ipc_recv(port, out, &mut from).map_err(Errno::from_syscall) {
            Ok(len) => Ok(Some(len)),
            Err(Errno::WouldBlock) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// An open stream and the shared ring its frames move through.
pub struct LiveStream {
    client: StreamClient,
    region: SharedRegion,
    geometry: PcmGeometry,
}

impl LiveStream {
    /// Open a stream on `params`, take its notify mailbox, and attach a ring
    /// of the shape it was granted.
    ///
    /// # Errors
    ///
    /// [`OpenFailure`]; a stream opened before the step that failed is closed
    /// again first.
    pub fn open(transport: &mut RtAudio, params: &OpenParams) -> Result<Self, OpenFailure> {
        let client = StreamClient::open(transport, params).map_err(OpenFailure::Refused)?;
        match Self::equip(transport, &client) {
            Ok((region, geometry)) => Ok(Self {
                client,
                region,
                geometry,
            }),
            Err(failure) => {
                let _ = transport.release(client.grant().notify_endpoint);
                let _ = client.close(transport);
                Err(failure)
            }
        }
    }

    /// Bind `client`'s mailbox and hand the service its ring.
    fn equip(
        transport: &mut RtAudio,
        client: &StreamClient,
    ) -> Result<(SharedRegion, PcmGeometry), OpenFailure> {
        let grant = client.grant();
        transport.adopt(&grant).map_err(OpenFailure::Notify)?;
        let geometry = PcmGeometry::new(
            grant.ring_frames,
            grant.format,
            grant.channel_map.channels(),
        )
        .map_err(OpenFailure::Ring)?;
        let region = SharedRegion::create(geometry.region_len())
            .ok_or(OpenFailure::Ring(Errno::OutOfMemory))?;
        let granted = tairix_rt::shm_grant(region.id(), AUDIO_ENDPOINT);
        let handle =
            u64::try_from(granted).map_err(|_| OpenFailure::Ring(Errno::from_syscall(granted)))?;
        client
            .attach(transport, handle)
            .map_err(OpenFailure::Ring)?;
        Ok((region, geometry))
    }

    /// The stream.
    #[must_use]
    pub const fn client(&self) -> &StreamClient {
        &self.client
    }

    /// The stream, to start, stop or report on.
    pub fn client_mut(&mut self) -> &mut StreamClient {
        &mut self.client
    }

    /// The ring's shape.
    #[must_use]
    pub const fn geometry(&self) -> PcmGeometry {
        self.geometry
    }

    /// The mailbox this stream's notifications arrive in, for a caller that
    /// parks on a wait-set of its own.
    #[must_use]
    pub const fn notify_port(&self) -> u64 {
        self.client.grant().notify_endpoint
    }

    /// The shared ring, bound for one transfer.
    ///
    /// # Errors
    ///
    /// What the ring refuses when the service has corrupted its header.
    pub fn ring(&mut self) -> Result<PcmRing<'_>, Errno> {
        PcmRing::bind(self.region.bytes_mut(), self.geometry)
    }

    /// Publish `samples` so their first frame lands at `at`
    /// ([`StreamClient::write_at`]).
    ///
    /// # Errors
    ///
    /// As [`StreamClient::write_at`].
    pub fn write_at(&mut self, at: Frames, samples: &[u8]) -> Result<Written, Errno> {
        let mut ring = PcmRing::bind(self.region.bytes_mut(), self.geometry)?;
        self.client.write_at(&mut ring, at, samples)
    }

    /// Publish `samples` after what the ring already holds: the bytes it
    /// took, fewer where it filled.
    ///
    /// # Errors
    ///
    /// As [`StreamClient::write_at`].
    pub fn append(&mut self, samples: &[u8]) -> Result<usize, Errno> {
        let mut ring = PcmRing::bind(self.region.bytes_mut(), self.geometry)?;
        let at = ring.producer_position()?;
        let written = self.client.write_at(&mut ring, at, samples)?;
        let frames = usize::try_from(written.sample_frames).map_err(|_| Errno::OutOfRange)?;
        Ok(frames.saturating_mul(self.geometry.frame_bytes()))
    }

    /// The frames the ring holds that have not yet played.
    ///
    /// # Errors
    ///
    /// What the ring refuses when the service has corrupted its header.
    pub fn queued(&mut self) -> Result<u32, Errno> {
        self.ring()?.readable_frames()
    }

    /// The next notification for this stream, never parking
    /// ([`StreamClient::take_notify`]).
    ///
    /// # Errors
    ///
    /// As [`StreamClient::take_notify`].
    pub fn take_notify(&mut self, transport: &mut RtAudio) -> Result<Option<AudioNotify>, Errno> {
        self.client.take_notify(transport)
    }

    /// Close the stream and let go of its mailbox; its ring is unmapped as
    /// this is dropped.
    ///
    /// # Errors
    ///
    /// The service's refusal, or the transport's; the mailbox is let go
    /// either way.
    pub fn close(self, transport: &mut RtAudio) -> Result<(), Errno> {
        // Let go first: the service hands the closed stream's mailbox to the
        // next stream opened, which may be this process's on another thread.
        let released = transport.release(self.notify_port());
        let closed = self.client.close(transport);
        closed.and(released)
    }
}

/// What a program making its sound as it goes opens a stream as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlaybackRequest {
    /// The rate asked for, in hertz.
    pub rate: u32,
    /// Whether only that rate will do; otherwise the rate granted is the
    /// program's to meet.
    pub exact_rate: bool,
    /// The channels, signed 16-bit each.
    pub channels: ChannelMap,
    /// The latency asked for, in frames.
    pub latency_frames: u32,
    /// The most frames the stream's ring had no room for kept waiting.
    pub backlog_frames: u32,
}

/// Why a program has no playback stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlaybackRefusal {
    /// The rate asked for is none.
    Rate(Errno),
    /// There is no memory for the frames kept waiting.
    Memory,
    /// The audio service would not give a stream.
    Open(OpenFailure),
    /// The stream granted is not signed 16-bit at the channels asked, or not
    /// at the one rate that would do.
    Shape,
    /// The stream would not start.
    Start(Errno),
}

impl core::fmt::Display for PlaybackRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Rate(err) => write!(f, "the sound rate was refused ({err})"),
            Self::Memory => f.write_str("there is no memory for its sound"),
            Self::Open(why) => write!(f, "no sound stream could be had ({why})"),
            Self::Shape => f.write_str("the sound stream given is not the shape asked for"),
            Self::Start(err) => write!(f, "the sound stream would not start ({err})"),
        }
    }
}

/// A playback stream a program writes as it goes: what its ring has no room
/// for waits and is played first, and how much both hold is the program's to
/// pace by.
pub struct Playback {
    audio: RtAudio,
    stream: LiveStream,
    backlog: Backlog,
}

impl Playback {
    /// The stream `request` asks for, started.
    ///
    /// # Errors
    ///
    /// [`PlaybackRefusal`]; a stream opened before the step that failed is
    /// closed again first.
    pub fn open(request: &PlaybackRequest) -> Result<Self, PlaybackRefusal> {
        let mut audio = RtAudio::new();
        let rate = Rate::new(request.rate).map_err(PlaybackRefusal::Rate)?;
        let frame_bytes =
            SampleFormat::S16.bytes_per_sample() * usize::from(request.channels.channels());
        let backlog = Backlog::new(frame_bytes, request.backlog_frames)
            .map_err(|_| PlaybackRefusal::Memory)?;
        let params = OpenParams {
            device_id: 0,
            direction: StreamDirection::Playback,
            format: SampleFormat::S16,
            rate,
            channel_map: request.channels,
            role: StreamRole::Media,
            latency_target_frames: request.latency_frames,
            tenancy: Tenancy::Caller,
        };
        let mut stream = LiveStream::open(&mut audio, &params).map_err(PlaybackRefusal::Open)?;
        let grant = stream.client().grant();
        let shaped = grant.format == SampleFormat::S16
            && grant.channel_map == request.channels
            && (!request.exact_rate || grant.rate.hz() == request.rate);
        let started = if shaped {
            stream
                .client_mut()
                .start(&mut audio, Frames::new(0))
                .map_err(PlaybackRefusal::Start)
        } else {
            Err(PlaybackRefusal::Shape)
        };
        if let Err(refusal) = started {
            let _ = stream.close(&mut audio);
            return Err(refusal);
        }
        Ok(Self {
            audio,
            stream,
            backlog,
        })
    }

    /// What the service granted: the rate, the latency, the ring.
    #[must_use]
    pub fn grant(&self) -> StreamGrant {
        self.stream.client().grant()
    }

    /// The frames to keep queued so the stream plays on without a gap: the
    /// latency granted, at least `least`, never more than its ring holds.
    #[must_use]
    pub fn target(&self, least: u32) -> u32 {
        let grant = self.grant();
        grant
            .granted_latency_frames
            .max(least)
            .min(grant.ring_frames)
    }

    /// The stream's notices watched on the program's wait-set `set` under
    /// `token`, or watched no longer, as `op` says.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    pub fn watch(&self, set: u64, op: WaitSetOp, token: u64) -> Result<(), Errno> {
        watch(set, op, self.stream.notify_port(), token)
    }

    /// The frames queued and not yet played, the backlog's counted; none
    /// where the ring cannot be read.
    pub fn queued(&mut self) -> Option<u32> {
        let ring = self.stream.queued().ok()?;
        Some(ring.saturating_add(self.backlog.frames()))
    }

    /// `samples` played after what is queued.
    ///
    /// # Errors
    ///
    /// The stream's refusal: what waited is let go with it.
    pub fn play(&mut self, samples: &[u8]) -> Result<(), Errno> {
        let stream = &mut self.stream;
        self.backlog.play(samples, |bytes| stream.append(bytes))
    }

    /// What waits offered to the ring again, as a notice says it has room.
    ///
    /// # Errors
    ///
    /// The stream's refusal: what waited is let go with it.
    pub fn feed(&mut self) -> Result<(), Errno> {
        let stream = &mut self.stream;
        self.backlog.feed(|bytes| stream.append(bytes))
    }

    /// What waits let go: the sound it belongs to has stopped.
    pub fn forget(&mut self) {
        self.backlog.forget();
    }

    /// Every notice taken, so the mailbox's readiness is spent.
    ///
    /// # Errors
    ///
    /// [`Errno::DeviceOffline`] where one says the device went away, and
    /// [`Errno::BrokenPipe`] where one says the service stopped reading the
    /// stream: either way it moves no frame again, and is to be closed. A
    /// notice that cannot be taken is the mailbox's error, and the stream is
    /// to be closed too: what it says is no longer known.
    pub fn drain_notices(&mut self) -> Result<(), Errno> {
        let ours = self.stream.client().grant().stream_id;
        let mut fate = Ok(());
        while let Some(notice) = self.stream.take_notify(&mut self.audio)? {
            match notice {
                AudioNotify::StateChanged {
                    stream_id,
                    state: StreamState::DeviceLost,
                    ..
                } if stream_id == ours => fate = Err(Errno::DeviceOffline),
                AudioNotify::StateChanged {
                    stream_id,
                    state: StreamState::Faulted,
                    ..
                } if stream_id == ours => fate = Err(Errno::BrokenPipe),
                _ => {}
            }
        }
        fate
    }

    /// The stream closed and its mailbox let go.
    pub fn close(mut self) {
        let _ = self.stream.close(&mut self.audio);
    }
}

/// How many capture streams the `AudioCapture` notice says are moving frames
/// on the machine: none before the audio service has published one.
#[must_use]
pub fn live_captures() -> u32 {
    let mut payload = [0u8; tairix_abi::notice::NOTICE_PAYLOAD_MAX];
    let read = tairix_rt::notice_read(NoticeTopic::AudioCapture, &mut payload);
    let Some(published) = usize::try_from(read)
        .ok()
        .and_then(|len| payload.get(..len))
    else {
        return 0;
    };
    match Notice::decode(NoticeTopic::AudioCapture, published) {
        Ok(Notice::AudioCapture { live }) => live,
        _ => 0,
    }
}
