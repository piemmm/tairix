//! A connection's protocol worker: the `tairix_smb` server engine, run as a
//! capability-empty sandbox session and driven by the front's frames
//! (`plans/SHARING.md` §1).
//!
//! The worker holds the connection's keys and everything parsed from the
//! client, and reaches nothing but its pipe to the front. It has no generator
//! of its own and no wall clock: the front keys its generator and tells it the
//! time, and it reads only the monotonic clock the sandbox allows.

use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};
use tairix_rng::fast::FastRng;
use tairix_rng::rand::RandU64;
use tairix_sandbox::session::{FrameOut, SessionService, SessionStep};
use tairix_smb::server::{Environment, Server};
use tairix_smb::SmbError;
use zeroize::Zeroize;

use crate::frames::{fragment_bytes, fragments, FromProtocol, Reassembly, ToProtocol, CHUNK_MAX};

/// The monotonic clock a protocol worker reads.
pub trait Clock {
    /// The uptime now.
    fn uptime(&self) -> Duration64;
}

/// What the engine draws on: the front-keyed generator, and the wall clock as
/// the front last told it.
struct WorkerEnv {
    rng: FastRng,
    wall: Time64,
    anchored: Duration64,
    now: Duration64,
}

impl Environment for WorkerEnv {
    fn random(&mut self, out: &mut [u8]) -> Result<(), SmbError> {
        self.rng.fill_bytes(out);
        Ok(())
    }

    fn now(&self) -> Time64 {
        let elapsed = self
            .now
            .saturating_total_nanos()
            .saturating_sub(self.anchored.saturating_total_nanos());
        self.wall.saturating_add(Duration64::from_nanos(elapsed))
    }
}

/// A running connection.
struct Running {
    server: Server,
    env: WorkerEnv,
    deadline: Option<Duration64>,
    seed_wanted: bool,
}

/// The protocol worker.
pub struct Protocol<C: Clock> {
    clock: C,
    running: Option<Running>,
    reassembly: Reassembly,
}

impl<C: Clock> core::fmt::Debug for Protocol<C> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Protocol")
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

impl<C: Clock> Protocol<C> {
    /// A worker waiting for its connection's first frame.
    #[must_use]
    pub fn new(clock: C) -> Self {
        Self {
            clock,
            running: None,
            reassembly: Reassembly::default(),
        }
    }

    /// Act on one whole frame; whether the connection goes on.
    fn frame(&mut self, frame: ToProtocol, out: &mut dyn FrameOut) -> Result<bool, SmbError> {
        let now = self.clock.uptime();
        let running = match (frame, self.running.as_mut()) {
            (
                ToProtocol::Start {
                    config,
                    uptime,
                    wall,
                    seed,
                },
                None,
            ) => {
                let running = Running {
                    server: Server::new(config, uptime),
                    env: WorkerEnv {
                        rng: FastRng::from_key(&seed),
                        wall,
                        anchored: uptime,
                        now,
                    },
                    deadline: None,
                    seed_wanted: false,
                };
                self.running.insert(running)
            }
            (frame, Some(running)) => {
                running.env.now = now;
                let Running { server, env, .. } = running;
                // A failure ends the connection inside the engine, which the
                // report below carries to the front.
                let _ = match frame {
                    ToProtocol::Received(bytes) => server.receive(&bytes, env),
                    ToProtocol::Answer { token, answer } => server.answer(token, answer, env),
                    ToProtocol::Tick(uptime) => server.tick(uptime),
                    ToProtocol::Shares { session, shares } => {
                        server.set_shares(session, shares);
                        Ok(())
                    }
                    ToProtocol::Revoke { session, share } => {
                        server.revoke(session, &share);
                        Ok(())
                    }
                    ToProtocol::Expire { session } => {
                        server.expire(session);
                        Ok(())
                    }
                    ToProtocol::Reseed(mut seed) => {
                        env.rng.perturb(&seed);
                        seed.zeroize();
                        running.seed_wanted = false;
                        Ok(())
                    }
                    ToProtocol::Clock { wall, uptime } => {
                        env.wall = wall;
                        env.anchored = uptime;
                        Ok(())
                    }
                    ToProtocol::Pending { token } => server.going_async(token),
                    ToProtocol::LeaseBreak { session, notice } => {
                        server.lease_break(session, &notice)
                    }
                    ToProtocol::Start { .. } => return Err(SmbError::Protocol),
                };
                running
            }
            (_, None) => return Err(SmbError::Protocol),
        };
        Self::report(running, out)
    }

    /// Tell the front everything the engine has for it; whether the
    /// connection goes on.
    fn report(running: &mut Running, out: &mut dyn FrameOut) -> Result<bool, SmbError> {
        let output = running.server.take_output();
        for chunk in output.chunks(CHUNK_MAX) {
            send(out, &FromProtocol::Send(chunk.to_vec()))?;
        }
        while let Some(request) = running.server.next_request() {
            send(out, &FromProtocol::Request(request))?;
        }
        if running.server.is_closed() {
            send(out, &FromProtocol::Closed)?;
            return Ok(false);
        }
        let deadline = running.server.deadline();
        if deadline != running.deadline {
            running.deadline = deadline;
            send(out, &FromProtocol::Deadline(deadline))?;
        }
        if running.env.rng.perturb_due() && !running.seed_wanted {
            running.seed_wanted = true;
            send(out, &FromProtocol::WantSeed)?;
        }
        Ok(true)
    }
}

impl<C: Clock> SessionService for Protocol<C> {
    fn handle(&mut self, request: &[u8], out: &mut dyn FrameOut) -> SessionStep {
        let mut frame = match self.reassembly.take(request) {
            Ok(Some(frame)) => frame,
            Ok(None) => return SessionStep::Continue,
            Err(_) => return SessionStep::Finished,
        };
        let decoded = ToProtocol::decode(&frame);
        if decoded.as_ref().is_ok_and(ToProtocol::is_secret) {
            frame.zeroize();
        }
        match decoded.and_then(|frame| self.frame(frame, out)) {
            Ok(true) => SessionStep::Continue,
            Ok(false) | Err(_) => SessionStep::Finished,
        }
    }
}

/// Send one frame in its fragments.
fn send(out: &mut dyn FrameOut, frame: &FromProtocol) -> Result<(), SmbError> {
    let bytes: Vec<u8> = frame.encode()?;
    for (more, piece) in fragments(&bytes) {
        out.frame(&fragment_bytes(more, piece)?)
            .map_err(|_| SmbError::Protocol)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
