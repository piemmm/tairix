//! How a session's sound is paced (`plans/RISCOS-EMULATOR.md` §11.1): every
//! frame taken from its worker this run, what the worker was last told of
//! its speaker, and whether the speaker's notices are worth a wake. A
//! session whose sound has fallen silent with nothing left to play leaves
//! them unwatched, so an idle session wakes neither process; the run's count
//! outlives any one speaker, as the worker counts what it sent.

use tairix_riscos_session::protocol::{self, SOUND_FRAME};

/// How a session's speaker stands: its rate, the frames it keeps queued,
/// and those it holds now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The rate it was granted, in hertz.
    pub rate: u32,
    /// The frames it keeps queued.
    pub target: u32,
    /// The frames it holds.
    pub queued: u32,
}

/// A session's run, as its sound is paced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pacing {
    /// Every frame taken from the worker this run, a speaker or none.
    received: u64,
    /// The standing the worker was last told of the speaker it has.
    told: Option<protocol::Speaker>,
    /// No sound has come since the run began, or since the worker said its
    /// sound fell silent.
    silent: bool,
}

impl Default for Pacing {
    fn default() -> Self {
        Self::new()
    }
}

impl Pacing {
    /// A run begun: silent, and the worker told of no speaker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            received: 0,
            told: None,
            silent: true,
        }
    }

    /// `bytes` of the worker's sound taken.
    pub fn taken(&mut self, bytes: usize) {
        let frames = u64::try_from(bytes / SOUND_FRAME).unwrap_or(u64::MAX);
        self.received = self.received.saturating_add(frames);
        self.silent = false;
    }

    /// The worker's sound fell silent.
    pub const fn fell_silent(&mut self) {
        self.silent = true;
    }

    /// Whether the speaker's notices may rest: the sound silent, and the
    /// worker last told the speaker holds nothing, so none could be news to
    /// it.
    #[must_use]
    pub fn rests(&self) -> bool {
        self.silent && self.told.is_some_and(|told| told.queued == 0)
    }

    /// The speaker as it stands, where the worker has not been told so
    /// already.
    pub fn news(&mut self, standing: Standing) -> Option<protocol::Speaker> {
        let standing = protocol::Speaker {
            rate: standing.rate,
            target: standing.target,
            queued: standing.queued,
            received: self.received,
        };
        (self.told != Some(standing)).then(|| {
            self.told = Some(standing);
            standing
        })
    }

    /// The speaker let go: the worker told afresh of the next.
    pub const fn let_go(&mut self) {
        self.told = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STANDING: Standing = Standing {
        rate: 48_000,
        target: 2_048,
        queued: 0,
    };

    #[test]
    fn notices_rest_once_the_sound_is_silent_and_the_worker_told_nothing_waits() {
        let mut pacing = Pacing::new();
        assert!(!pacing.rests(), "the worker not yet told the speaker");
        pacing.news(STANDING).expect("news");
        assert!(pacing.rests(), "silent from the first, nothing queued");
        pacing.taken(SOUND_FRAME);
        assert!(!pacing.rests(), "sound came");
        pacing.fell_silent();
        pacing
            .news(Standing {
                queued: 300,
                ..STANDING
            })
            .expect("news");
        assert!(!pacing.rests(), "silent, but the worker told some waits");
        pacing.news(STANDING).expect("news");
        assert!(pacing.rests());
    }

    #[test]
    fn the_worker_is_told_only_what_changed() {
        let mut pacing = Pacing::new();
        let first = pacing.news(STANDING).expect("news");
        assert_eq!(pacing.news(STANDING), None);
        pacing.taken(3 * SOUND_FRAME);
        assert_eq!(pacing.news(STANDING).map(|told| told.received), Some(3));
        assert_eq!(first.received, 0);
    }

    #[test]
    fn a_speaker_let_go_leaves_the_run_s_count_for_the_next() {
        let mut pacing = Pacing::new();
        pacing.taken(4 * SOUND_FRAME);
        pacing.news(STANDING).expect("told");
        pacing.let_go();
        pacing.fell_silent();
        assert!(!pacing.rests(), "silent, but the next speaker not yet told");
        let told = pacing.news(STANDING).expect("the next speaker told afresh");
        assert_eq!(told.received, 4, "as the worker counts what it sent");
    }
}
