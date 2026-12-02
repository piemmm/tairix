//! A session's speaker: its own `audio-v1` stream, opened and closed on the
//! file worker so the window loop never waits on the audio service, the
//! worker's sound played into it, and its standing told to the worker as it
//! changes, so the stream's clock paces the guest's sound
//! (`plans/RISCOS-EMULATOR.md` §11.1). While the guest is silent and the
//! stream has played all it held, its notices go unwatched, so an idle
//! session wakes neither process.

use alloc::format;
use alloc::string::String;

use tairix_abi::driver::audio::ChannelMap;
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::Errno;
use tairix_audio::live::{Playback, PlaybackRefusal, PlaybackRequest};
use tairix_riscos_session::protocol::{self, SOUND_FRAME};

/// The rate asked for; the worker carries its sound to whatever is granted.
const RATE: u32 = 48_000;
/// The latency asked for, and the least the worker is asked to keep queued,
/// in frames: a few of the guest's centisecond buffers.
const LATENCY_FRAMES: u32 = 2_048;
const LEAST_TARGET: u32 = 960;
/// The most frames the ring had no room for kept waiting: half a second.
const BACKLOG_FRAMES: u32 = RATE / 2;

/// A stream for a session, started, or why the session is silent.
pub fn open() -> Result<Playback, String> {
    let request = PlaybackRequest {
        rate: RATE,
        exact_rate: false,
        channels: ChannelMap::STEREO,
        latency_frames: LATENCY_FRAMES,
        backlog_frames: BACKLOG_FRAMES,
    };
    Playback::open(&request).map_err(|refusal| match refusal {
        PlaybackRefusal::Rate(err) => format!("its sound rate was refused ({err})"),
        PlaybackRefusal::Open(why) => format!("no sound stream could be had ({why})"),
        PlaybackRefusal::Shape => String::from("the sound stream given is not 16-bit stereo"),
        PlaybackRefusal::Start(err) => format!("the sound stream would not start ({err})"),
    })
}

/// A session's speaker, its notices watched on the window loop's wait-set
/// while it has sound to pace.
pub struct Speaker {
    playback: Playback,
    target: u32,
    /// Every frame taken from the worker.
    received: u64,
    set: u64,
    token: u64,
    /// The standing the worker was last told.
    told: Option<protocol::Speaker>,
    /// The worker said its sound fell silent, and none has come since.
    silent: bool,
    /// Its notices go unwatched: silent, with nothing left to play.
    resting: bool,
}

impl Speaker {
    /// `playback`, its notices to be watched on `set` under `token` once it
    /// listens.
    #[must_use]
    pub fn new(playback: Playback, set: u64, token: u64) -> Self {
        let grant = playback.grant();
        let target = grant
            .granted_latency_frames
            .max(LEAST_TARGET)
            .min(grant.ring_frames);
        Self {
            playback,
            target,
            received: 0,
            set,
            token,
            told: None,
            silent: false,
            resting: true,
        }
    }

    /// Its notices watched, those come meanwhile taken.
    ///
    /// # Errors
    ///
    /// Why its notices cannot be watched, or a notice saying the stream
    /// will play no more: without its notices nothing would tell the worker
    /// it wants more.
    pub fn listen(&mut self) -> Result<(), Errno> {
        self.watch(WaitSetOp::Add)?;
        self.resting = false;
        self.playback.drain_notices()
    }

    fn watch(&self, op: WaitSetOp) -> Result<(), Errno> {
        let port = self.playback.notify_port();
        let done = tairix_rt::waitset_ctl(self.set, op, WaitSourceKind::Port, port, self.token);
        if done < 0 {
            return Err(Errno::from_syscall(done));
        }
        Ok(())
    }

    /// How it stands, where the worker has not been told so already.
    pub fn news(&mut self) -> Option<protocol::Speaker> {
        let standing = protocol::Speaker {
            rate: self.playback.grant().rate.hz(),
            target: self.target,
            queued: self.playback.queued().unwrap_or(0),
            received: self.received,
        };
        (self.told != Some(standing)).then(|| {
            self.told = Some(standing);
            standing
        })
    }

    /// The worker's sound fell silent.
    pub const fn silent(&mut self) {
        self.silent = true;
    }

    /// Its notices left unwatched where the worker is silent and was last
    /// told it holds nothing: none could be news to it, and the stream wakes
    /// nobody until the worker's sound comes again.
    ///
    /// # Errors
    ///
    /// Why its notices cannot be set aside.
    pub fn rest(&mut self) -> Result<(), Errno> {
        if self.resting || !self.silent || self.told.is_none_or(|told| told.queued > 0) {
            return Ok(());
        }
        self.watch(WaitSetOp::Del)?;
        self.resting = true;
        Ok(())
    }

    /// The worker's `frames` played after what is queued.
    ///
    /// # Errors
    ///
    /// The stream's refusal, or why its notices cannot be watched again.
    pub fn play(&mut self, frames: &[u8]) -> Result<(), Errno> {
        if self.resting {
            self.listen()?;
        }
        self.silent = false;
        self.received = self
            .received
            .saturating_add((frames.len() / SOUND_FRAME) as u64);
        self.playback.play(frames)
    }

    /// Its notices taken and what waits for the ring offered again.
    ///
    /// # Errors
    ///
    /// The stream's refusal, or a notice saying it will play no more.
    pub fn woke(&mut self) -> Result<(), Errno> {
        self.playback.drain_notices()?;
        self.playback.feed()
    }

    /// Its notices no longer watched: the stream, for the file worker to
    /// close off the window loop.
    pub fn release(self) -> Playback {
        if !self.resting {
            let _ = self.watch(WaitSetOp::Del);
        }
        self.playback
    }
}
