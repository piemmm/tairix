//! A session's speaker: its own `audio-v1` stream, opened and closed on the
//! program's audio worker so neither the window loop nor the file worker
//! waits on the audio service, the worker's sound played into it, and its
//! standing told to the worker as it changes, so the stream's clock paces the
//! guest's sound (`plans/RISCOS-EMULATOR.md` §11.1). When its notices are
//! watched is the session's pacing's to say (`tairix_riscos_app::pacing`).

use tairix_abi::driver::audio::ChannelMap;
use tairix_audio::live::{Pace, Playback, PlaybackRequest, Wakes};
use tairix_riscos_app::pacing::Standing;

/// The rate asked for; the worker carries its sound to whatever is granted.
const RATE: u32 = 48_000;
/// The latency asked for, in frames: a few of the guest's centisecond
/// buffers.
const LATENCY_FRAMES: u32 = 2_048;
/// The least the worker is asked to keep queued: two of the guest's
/// centisecond buffers, at the rate granted.
const LEAST_TARGET_PER_SECOND: u32 = 50;
/// The most frames the ring had no room for kept waiting: half a second.
const BACKLOG_FRAMES: u32 = RATE / 2;

/// The stream a session asks for, its notices to wake `wakes` once the
/// session's sound comes.
pub const fn request(wakes: Wakes) -> PlaybackRequest {
    PlaybackRequest {
        rate: RATE,
        exact_rate: false,
        channels: ChannelMap::STEREO,
        latency_frames: LATENCY_FRAMES,
        backlog_frames: BACKLOG_FRAMES,
        wakes,
        pace: Pace::Notices,
    }
}

/// How a speaker stands: its rate, the frames it keeps queued, and those it
/// holds now.
pub fn standing(playback: &mut Playback) -> Standing {
    Standing {
        rate: playback.grant().rate.hz(),
        target: playback.target(LEAST_TARGET_PER_SECOND),
        queued: playback.queued().unwrap_or(0),
    }
}
