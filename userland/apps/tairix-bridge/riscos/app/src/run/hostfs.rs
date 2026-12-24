//! A session's HostFS worker: the session's server over its grants, on a
//! thread of its own, so one session's slow filesystem holds up neither
//! another session's files nor the front end's starts and grants.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::ProcId;
use tairix_riscos_filing::hostfs::protocol::Refusal;
use tairix_riscos_filing::hostfs::server::Server;
use tairix_riscos_session::protocol::Context;
use tairix_rt::sync::WorkerWake;
use tairix_rt::work::Worker;
use tairix_rt::Dir;
use tairix_util::defer::{Admit, JobQueue};
use tairix_window::app;

use crate::files::{deliver, Delivered, Launch};
use tairix_riscos_app::APP_NAME;

/// The worker, its server held until the session ends.
pub type HostFsWorker = Worker<Option<Box<Server<Dir>>>, Job, Done, JobQueue<Job, Done>>;

/// The worker to serve `server`, not yet started: made by the file worker as
/// it starts the session, so a refusal lets the server go there and not on
/// the window loop. None where there is no memory for its jobs.
pub fn worker(server: Box<Server<Dir>>) -> Option<HostFsWorker> {
    Worker::queued(serve, Some(server), WorkerWake::create(), JOBS).ok()
}

/// The jobs waiting at once before one is given a room of its own: a relay
/// from each of a few of the session's contexts, and a delivery. A context parks on
/// its relay, so the session's contexts bound how many there are.
const JOBS: usize = 8;

/// A job.
pub enum Job {
    /// A HostFS request: a directory a reveal names given a location minted
    /// to `desktop`, none where the front end has no desktop to ask.
    Relay {
        /// Its serial.
        serial: u32,
        /// The context it is made for.
        context: Context,
        /// The request.
        request: Vec<u8>,
        /// The desktop's session.
        desktop: Option<ProcId>,
    },
    /// A launch delivered to the session: the job holds what it runs until
    /// it is done.
    Deliver {
        /// The launch.
        launch: Option<Launch>,
    },
    /// The session ended: its server let go here, off the window loop.
    End,
}

/// What a job came to.
pub enum Done {
    /// The reply to relay `serial`, none once the session has ended, and the
    /// location a reveal's directory was minted as, for the desktop to show.
    Relayed {
        /// Its serial.
        serial: u32,
        /// The context it was made for.
        context: Context,
        /// The reply.
        reply: Option<Vec<u8>>,
        /// The location.
        revealed: Option<u64>,
        /// The request writes: it changes a file or opens one to.
        writes: bool,
    },
    /// A launch delivered, or why not.
    Delivered(Result<Delivered, String>),
    /// The server let go.
    Ended,
}

fn serve(server: &mut Option<Box<Server<Dir>>>, job: &mut Job) -> Done {
    match job {
        Job::Relay {
            serial,
            context,
            request,
            desktop,
        } => {
            let (mut revealed, mut writes) = (None, false);
            let reply = server.as_mut().map(|server| {
                let mut reply = Vec::new();
                writes = server.serve_revealing(request, &mut reply, &mut |dir| {
                    let to = desktop.ok_or(Refusal::Failed)?;
                    let location =
                        tairix_rt::fd_grant_location(dir.fd(), to).map_err(|_| Refusal::Failed)?;
                    revealed = Some(location);
                    Ok(())
                });
                reply
            });
            Done::Relayed {
                serial: *serial,
                context: *context,
                reply,
                revealed,
                writes,
            }
        }
        Job::Deliver { launch } => Done::Delivered(match (server.as_mut(), launch.take()) {
            (Some(server), Some(launch)) => deliver(server, launch, true, false),
            (None, _) => Err(String::from("its session has ended")),
            (Some(_), None) => Err(String::from("nothing was handed over")),
        }),
        Job::End => {
            *server = None;
            Done::Ended
        }
    }
}

/// A session's HostFS worker, its wake watched on the loop's wait-set under
/// the session's own token until it is let go.
pub struct HostFs {
    worker: Arc<HostFsWorker>,
    set: u64,
    token: u64,
}

impl HostFs {
    /// `worker` started, its wake watched on `set` under `token`. Where no
    /// thread or wake can be had, its jobs are done on the loop.
    pub fn start(worker: Arc<HostFsWorker>, set: u64, token: u64) -> Self {
        app::start_worker(APP_NAME, &worker, set, token, "HostFS");
        Self { worker, set, token }
    }

    /// The token its wake fires under.
    pub const fn token(&self) -> u64 {
        self.token
    }

    /// `job` handed to the worker: false where there was no memory for a
    /// room of its own past a full queue.
    pub fn submit(&self, job: Job) -> bool {
        self.worker.submit_as(job, Admit::BoundElseOwn).is_ok()
    }

    /// Its wake drained, on the turn the loop's wait reported its token.
    pub fn drain(&self) {
        self.worker.wake().drain();
    }

    /// What it finished, each handed to `each`.
    pub fn collect(&self, each: impl FnMut(Done)) {
        self.worker.collect_landed(each);
    }
}

/// Its wake leaves the wait-set first, so an answer left unread in the pipe
/// cannot keep the token firing until the thread has gone.
impl Drop for HostFs {
    fn drop(&mut self) {
        if let Some(read) = self.worker.wake().read_end() {
            let _ = tairix_rt::waitset_ctl(
                self.set,
                WaitSetOp::Del,
                WaitSourceKind::Stream,
                u64::from(read),
                self.token,
            );
        }
        self.worker.stop();
    }
}
