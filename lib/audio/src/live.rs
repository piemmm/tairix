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

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

use tairix_abi::audio::{
    AudioNotify, OpenParams, StreamGrant, StreamRole, Tenancy, AUDIO_ENDPOINT, AUDIO_NOTIFY_LEN,
};
use tairix_abi::driver::audio::{ChannelMap, Frames, Rate, SampleFormat, StreamDirection};
use tairix_abi::driver::audio_ring::{PcmGeometry, PcmRing};
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::{Errno, Notice, NoticeTopic, ORIGIN_WIRE_LEN};
use tairix_rt::shm::SharedRegion;
use tairix_rt::sync::WorkerWake;
use tairix_rt::work::Worker;
use tairix_util::defer::{Admit, JobQueue};

use crate::backlog::Backlog;
use crate::cushion::{self, Cushion};
use crate::mailbox::{Bound, Mailboxes, Watch, Watched};
pub use crate::mailbox::{Pace, Wakes};
use crate::stream::{AudioTransport, OpenFailure, StreamClient, Written};

/// Notifications a stream's mailbox holds from the service, its one sender,
/// before the service holds its next until this client drains: well past the
/// periods a client can fall behind by before its next wake drains them all.
const NOTIFY_CAPACITY: usize = 64;

/// The wait-set token the blocking wait parks on its mailbox under.
const NOTIFY_TOKEN: u64 = 1;

/// The kernel, as a stream's mailbox is held through it.
struct Kernel;

impl Mailboxes for Kernel {
    fn bind(&mut self, port: u64) -> Result<(), Errno> {
        let bound = tairix_rt::port_bind(port, AUDIO_NOTIFY_LEN, NOTIFY_CAPACITY);
        if bound < 0 {
            return Err(Errno::from_syscall(bound));
        }
        Ok(())
    }

    fn admit(&mut self, port: u64) -> Result<(), Errno> {
        tairix_rt::port_admit(port, AUDIO_ENDPOINT)
    }

    fn unbind(&mut self, port: u64) -> Result<(), Errno> {
        tairix_rt::port_unbind(port)
    }

    fn watch(&mut self, set: u64, op: WaitSetOp, port: u64, token: u64) -> Result<(), Errno> {
        watch(set, op, port, token)
    }
}

/// The audio service's rendezvous, and the mailboxes its streams'
/// notifications arrive in.
pub struct RtAudio {
    /// The mailboxes this process has bound, each admitted to the service.
    bound: Bound,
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
            bound: Bound::new(),
            parked: None,
            watching: None,
        }
    }

    /// Take the mailbox `grant` names for the stream's notifications.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to bind the mailbox or to admit the service to
    /// it, or [`Errno::OutOfMemory`] recording it; one bound but refused
    /// admission is let go again.
    pub fn adopt(&mut self, grant: &StreamGrant) -> Result<(), Errno> {
        self.bound.adopt(grant.notify_endpoint, &mut Kernel)
    }

    /// Let go of `mailbox`, bound for a stream now closed, and anything still
    /// waiting in it; one this transport did not bind is left alone.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to unbind it.
    pub fn release(&mut self, mailbox: u64) -> Result<(), Errno> {
        if !self.bound.holds(mailbox) {
            return Ok(());
        }
        if self.watching == Some(mailbox) {
            self.watching = None;
            if let Some(set) = self.parked {
                let _ = watch(set, WaitSetOp::Del, mailbox, NOTIFY_TOKEN);
            }
        }
        self.bound.release(mailbox, &mut Kernel).map(drop)
    }

    /// `mailbox`, refused unless this transport bound it for a stream.
    fn bound(&self, mailbox: u64) -> Result<u64, Errno> {
        if self.bound.holds(mailbox) {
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
            tairix_rt::waitset_wait(set, u64::MAX)?.ok_or(Errno::TimedOut)?;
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
        let granted =
            tairix_rt::shm_grant(region.id(), AUDIO_ENDPOINT, tairix_abi::ShareTerms::Open);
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
    fn append(&mut self, samples: &[u8]) -> Result<usize, Errno> {
        let mut ring = PcmRing::bind(self.region.bytes_mut(), self.geometry)?;
        let at = ring.producer_position()?;
        let written = self.client.write_at(&mut ring, at, samples)?;
        let frames = usize::try_from(written.sample_frames).map_err(|_| Errno::OutOfRange)?;
        Ok(frames.saturating_mul(self.geometry.frame_bytes()))
    }

    /// `frames` of silence published after what the ring already holds, as
    /// many as it has room for.
    ///
    /// # Errors
    ///
    /// What the ring refuses when the service has corrupted its header.
    fn append_silence(&mut self, frames: u32) -> Result<(), Errno> {
        self.ring()?.write_silence(frames).map(drop)
    }

    /// The whole frames `samples` holds.
    fn frames(&self, samples: &[u8]) -> u32 {
        u32::try_from(samples.len() / self.geometry.frame_bytes()).unwrap_or(u32::MAX)
    }

    /// The frames the ring holds that have not yet played.
    ///
    /// # Errors
    ///
    /// What the ring refuses when the service has corrupted its header.
    fn queued(&mut self) -> Result<u32, Errno> {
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
    /// The most frames the stream's ring had no room for kept waiting.
    pub backlog_frames: u32,
    /// What its notices wake while they are watched.
    pub wakes: Wakes,
    /// What paces the program writing it.
    pub pace: Pace,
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
/// pace by, kept to a target as deep as the program has been late. Its
/// notices wake the program's wait-set while it listens.
pub struct Playback {
    audio: RtAudio,
    stream: LiveStream,
    backlog: Backlog,
    cushion: Cushion,
    watched: Watched,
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
            latency_target_frames: cushion::asked(request.rate),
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
        let port = stream.notify_port();
        Ok(Self {
            audio,
            stream,
            backlog,
            cushion: Cushion::new(grant.rate.hz(), grant.ring_frames, request.pace),
            watched: Watched::new(port, request.wakes, request.pace),
        })
    }

    /// What the service granted: the rate, the latency, the ring.
    #[must_use]
    pub fn grant(&self) -> StreamGrant {
        self.stream.client().grant()
    }

    /// The frames to keep queued so the stream plays on without a gap: as few
    /// as the program has shown it can do with, so more once it has written
    /// late.
    #[must_use]
    pub const fn target(&self) -> u32 {
        self.cushion.target()
    }

    /// Its notices watched on the wait-set it was opened for, those come
    /// while they rested taken; or set aside to wake nobody. A program makes
    /// it so whatever it was, asking the kernel nothing where they are as
    /// asked already: the service tells a live stream its ring moved every
    /// period, holding sound or none, so notices watched for nothing cost a
    /// wake a period. A program not listening rests ([`Self::rest`]). A
    /// refusal that leaves the stream playing is said through `say`, once
    /// until the kernel makes a change.
    ///
    /// # Errors
    ///
    /// [`Unheard`]: the stream is to be let go.
    pub fn set_listening(
        &mut self,
        listening: bool,
        say: impl FnOnce(&dyn core::fmt::Display),
    ) -> Result<(), Unheard> {
        if !listening {
            self.rest();
        }
        match self.watched.set_listening(&mut Kernel, listening) {
            Watch::Done(true) => self.drain_notices().map_err(Unheard::Ended),
            Watch::Done(false) | Watch::StillUnchanged => Ok(()),
            Watch::Unchanged(err) => {
                say(&Unchanged { listening, err });
                Ok(())
            }
            Watch::Deaf(err) => Err(Unheard::Deaf(err)),
        }
    }

    /// Its notices taken, as they woke the program, and what waits offered
    /// to the ring again.
    ///
    /// # Errors
    ///
    /// [`Unheard::Ended`]: a notice said the stream will move no frame again,
    /// or the stream refused what waited.
    pub fn woke(&mut self) -> Result<(), Unheard> {
        self.drain_notices().map_err(Unheard::Ended)?;
        let stream = &mut self.stream;
        self.backlog
            .feed(|bytes| stream.append(bytes))
            .map_err(Unheard::Ended)
    }

    /// The frames queued and not yet played, the backlog's counted; none
    /// where the ring cannot be read.
    pub fn queued(&mut self) -> Option<u32> {
        self.held().ok()
    }

    /// The frames the ring and the backlog hold.
    fn held(&mut self) -> Result<u32, Errno> {
        Ok(self.stream.queued()?.saturating_add(self.backlog.frames()))
    }

    /// `samples` played after what is queued, the target deepened where they
    /// came late, and silence ahead of them where a program keeping its own
    /// clock let its queue run dry.
    ///
    /// # Errors
    ///
    /// [`Unheard::Ended`]: the stream refused them, and what waited is let go
    /// with them.
    pub fn play(&mut self, samples: &[u8]) -> Result<(), Unheard> {
        self.refill(samples).map_err(Unheard::Ended)
    }

    fn refill(&mut self, samples: &[u8]) -> Result<(), Errno> {
        let (found, written) = (self.held()?, self.stream.frames(samples));
        let silence = self.cushion.refilling(found, written);
        let stream = &mut self.stream;
        if silence > 0 {
            stream.append_silence(silence)?;
        }
        self.backlog.play(samples, |bytes| stream.append(bytes))?;
        let holds = self.held()?;
        self.cushion.refilled(written, holds);
        Ok(())
    }

    /// The program has nothing to play for now: what its queue drains of
    /// until it next plays is no lateness of its.
    pub const fn rest(&mut self) {
        self.cushion.rest();
    }

    /// What waits let go: the sound it belongs to has stopped.
    pub fn forget(&mut self) {
        self.backlog.forget();
        self.rest();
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
    fn drain_notices(&mut self) -> Result<(), Errno> {
        self.stream.client.drain_notices(&mut self.audio)
    }

    /// Its notices watched no longer and what waited let go: the stream, for
    /// its owner to close off its loop, and the kernel's refusal to stop
    /// watching them, which leaves the program's wait-set holding a mailbox
    /// the next stream may be given.
    fn let_go(mut self) -> (Closing, Option<Unwatched>) {
        let unwatched = self.watched.stop(&mut Kernel).err().map(Unwatched);
        let Self { audio, stream, .. } = self;
        (Closing { audio, stream }, unwatched)
    }
}

/// Why a playback stream is to be let go: its sound will be heard no more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unheard {
    /// Its notices could not be watched, and its program writes it only as
    /// they wake it.
    Deaf(Errno),
    /// It will play no more: a notice said so, or it refused what was
    /// written.
    Ended(Errno),
}

impl core::fmt::Display for Unheard {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Deaf(err) => write!(f, "its sound stream could not be watched ({err})"),
            Self::Ended(err) => write!(f, "its sound stream failed ({err})"),
        }
    }
}

/// The kernel's refusal to change a stream's watch, the stream playing on.
struct Unchanged {
    listening: bool,
    err: Errno,
}

impl core::fmt::Display for Unchanged {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let asked = if self.listening {
            "watched"
        } else {
            "set aside"
        };
        write!(
            f,
            "a sound stream's notices could not be {asked} ({}); it plays on",
            self.err
        )
    }
}

/// The kernel's refusal to stop watching a stream let go.
struct Unwatched(Errno);

impl core::fmt::Display for Unwatched {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "a sound stream's notices could not be set aside ({})",
            self.0
        )
    }
}

/// A playback stream let go, to be closed on its program's audio worker.
pub struct Closing {
    audio: RtAudio,
    stream: LiveStream,
}

impl Closing {
    /// The stream closed and its mailbox let go.
    fn close(self) -> Result<(), Unclosed> {
        let Self { mut audio, stream } = self;
        stream.close(&mut audio).map_err(Unclosed)
    }
}

/// The service's refusal to close a stream, for its program to say: the
/// stream is the service's until the program ends.
pub struct Unclosed(Errno);

impl core::fmt::Display for Unclosed {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "a sound stream could not be closed ({})", self.0)
    }
}

/// Streams let go, held for their program to hand its audio worker.
#[derive(Default)]
pub struct Closings(Vec<Closing>);

impl Closings {
    /// `playback` let go and held, or closed here where there is no memory
    /// to hold it: the kernel's refusal to set its notices aside, and the
    /// service's to close it, said through `say`.
    pub fn let_go(&mut self, playback: Playback, mut say: impl FnMut(&dyn core::fmt::Display)) {
        let (closing, unwatched) = playback.let_go();
        if let Some(unwatched) = &unwatched {
            say(unwatched);
        }
        if self.0.try_reserve(1).is_ok() {
            self.0.push(closing);
        } else if let Err(unclosed) = closing.close() {
            say(&unclosed);
        }
    }

    /// Every stream held handed to `worker` to close, one there is no memory
    /// to queue closed here, the service's refusal then said through `say`.
    pub fn hand_to<T: Copy>(
        &mut self,
        worker: &AudioWorker<T>,
        mut say: impl FnMut(&dyn core::fmt::Display),
    ) {
        for closing in self.0.drain(..) {
            let refused = worker.submit_as(AudioJob::Close(Some(closing)), Admit::BoundElseOwn);
            if let Err(AudioJob::Close(Some(closing))) = refused {
                if let Err(unclosed) = closing.close() {
                    say(&unclosed);
                }
            }
        }
    }
}

/// What a program asks of its audio worker.
pub enum AudioJob<T> {
    /// Open the stream `request` asks for, for whatever `token` names.
    Open {
        /// Whose stream it is, as its program tells.
        token: T,
        /// The stream.
        request: PlaybackRequest,
    },
    /// Close a stream let go: taken as it is served.
    Close(Option<Closing>),
}

/// What a program's audio worker answers.
// Its answers are few and brief, one a stream opened or closed, so a slot the
// size of a stream costs less than an allocation for each stream opened.
#[allow(clippy::large_enum_variant)]
pub enum AudioDone<T> {
    /// The stream opened for `token`, or why there is none.
    Opened {
        /// Whose stream it is.
        token: T,
        /// The stream, or why there is none.
        playback: Result<Playback, PlaybackRefusal>,
    },
    /// A stream closed, or the service's refusal to close it, to be said.
    Closed(Option<Unclosed>),
}

/// A program's audio worker: the thread its calls to the audio service run
/// on — opening and closing its streams — so a service that stops answering
/// holds neither its window loop nor the workers keeping its state.
pub type AudioWorker<T> =
    Worker<(), AudioJob<T>, AudioDone<T>, JobQueue<AudioJob<T>, AudioDone<T>>>;

/// The jobs an audio worker holds before one is given a room of its own: a
/// few streams opening and closing at once.
const AUDIO_JOBS: usize = 4;

/// An audio worker waking its program over `wake`, for it to start.
///
/// # Errors
///
/// The refusal of the memory for its jobs.
pub fn audio_worker<T: Copy>(wake: WorkerWake) -> Result<AudioWorker<T>, TryReserveError> {
    Worker::queued(serve_audio::<T>, (), wake, AUDIO_JOBS)
}

/// Ask `worker` for the stream `request` describes, for `token`: whether it
/// was asked, which it is not only where there is no memory to.
#[must_use]
pub fn ask_stream<T: Copy>(worker: &AudioWorker<T>, token: T, request: PlaybackRequest) -> bool {
    worker
        .submit_as(AudioJob::Open { token, request }, Admit::BoundElseOwn)
        .is_ok()
}

/// One audio job done.
fn serve_audio<T: Copy>((): &mut (), job: &mut AudioJob<T>) -> AudioDone<T> {
    match job {
        AudioJob::Open { token, request } => AudioDone::Opened {
            token: *token,
            playback: Playback::open(request),
        },
        AudioJob::Close(closing) => {
            AudioDone::Closed(closing.take().and_then(|closing| closing.close().err()))
        }
    }
}

/// How many capture streams the `AudioCapture` notice says are moving frames
/// on the machine: none before the audio service has published one.
#[must_use]
pub fn live_captures() -> u32 {
    match tairix_rt::notice(NoticeTopic::AudioCapture) {
        Ok(Notice::AudioCapture { live }) => live,
        _ => 0,
    }
}
