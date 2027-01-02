//! The worker that makes the scene, the engine that draws it, and the images its frames are
//! drawn in: each takes longer than a frame may wait.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::Cell;
use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_daymark::gpu::{Engine, Passes, Targets};
use tairix_daymark::scene::{Fineness, Scene};
use tairix_daymark::Refused;
use tairix_gpu::{Context, Device, Error};
use tairix_parallel::Pool;
use tairix_rt::sync::WorkerWake;
use tairix_rt::thread::Thread;
use tairix_rt::work::{Worker, WorkerGuard};
use tairix_util::defer::{Admit, JobQueue};
use tairix_window::app;
use tairix_window::swapchain::{image_format, FRAMES};

use crate::program::{ALONG_TOKEN, APP_NAME, MAKER_TOKEN};

/// The share of the making that is the scene's: the rest is the engine's.
const SCENE: f32 = 0.9;

/// The jobs asked for at once: one making, and one letting go.
const ASKED: usize = 2;

/// The scene, and the engine that draws it.
pub(crate) struct Made {
    pub(crate) scene: Scene,
    pub(crate) engine: Engine,
}

/// How much of them is made, told as it goes on.
pub(crate) struct Along {
    share: AtomicU32,
    wake: WorkerWake,
}

impl Along {
    fn tell(&self, share: f32) {
        self.share.store(share.to_bits(), Ordering::Relaxed);
        self.wake.nudge();
    }

    /// The share of it behind, `woken` saying whether the loop's wait reported the wake.
    pub(crate) fn share(&self, woken: bool) -> f32 {
        if woken {
            self.wake.drain();
        }
        f32::from_bits(self.share.load(Ordering::Relaxed))
    }
}

/// What the worker is asked for.
enum Ask {
    /// The scene and its engine.
    All,
    /// Images to draw frames of an extent in.
    Targets((u32, u32)),
    /// To let such images go.
    LetGo(Option<Box<Targets>>),
}

/// Why there is no scene to draw, or nothing to draw it by.
#[derive(Debug)]
pub(crate) enum Unmade {
    /// The scene could not be made.
    Scene(Refused),
    /// The GPU would not draw it.
    Engine(Error),
}

impl fmt::Display for Unmade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(why) => write!(f, "the scene could not be made: {why}"),
            Self::Engine(why) => write!(f, "the GPU cannot draw the demo: {why}"),
        }
    }
}

/// What came of it.
pub(crate) enum Done {
    /// The scene and its engine, or why there is none.
    All(Result<Box<Made>, Unmade>),
    /// Images of the extent asked for, or the device's refusal.
    Targets(Result<Box<Targets>, Error>),
    /// They are gone.
    Gone,
}

/// What it makes them by.
struct Making {
    device: Device,
    context: Arc<Context>,
    pool: Arc<Pool>,
    along: Arc<Along>,
    passes: Option<Arc<Passes>>,
}

type Work = Worker<Making, Ask, Done, JobQueue<Ask, Done>>;

fn work(making: &mut Making, ask: &mut Ask) -> Done {
    match ask {
        Ask::All => Done::All(all(making)),
        Ask::Targets(extent) => {
            // None are asked for before there is an engine to draw in them.
            let passes = making.passes.as_ref().ok_or(Error::Stale);
            Done::Targets(passes.and_then(|passes| passes.targets(*extent)))
        }
        Ask::LetGo(gone) => {
            *gone = None;
            Done::Gone
        }
    }
}

fn all(making: &mut Making) -> Result<Box<Made>, Unmade> {
    let Making {
        device,
        context,
        pool,
        along,
        passes,
    } = making;
    let format = image_format(FRAMES).map_err(Unmade::Engine)?;
    // The device's driver compiles the programs, which the scene need not wait for.
    let compiled = {
        let on = (device.clone(), Arc::clone(context));
        Thread::spawn(move || Passes::new((&on.0, &on.1), format))
    };
    let told = &mut |share: f32| along.tell(share * SCENE);
    let (scene, stock) = Scene::new(Fineness::SHOWN, &**pool, told).map_err(Unmade::Scene)?;
    // Its thread answers unless it was never begun, and then they wait their turn.
    let compiled = compiled.ok().and_then(|thread| thread.join().ok());
    let compiled = compiled.unwrap_or_else(|| Passes::new((device, context), format));
    let engine = compiled
        .and_then(|compiled| Engine::of(compiled, &stock))
        .map_err(Unmade::Engine)?;
    *passes = Some(Arc::clone(engine.passes()));
    Box::try_new(Made { scene, engine }).map_err(|_| Unmade::Scene(Refused::Memory))
}

/// The worker, begun on the scene.
pub(crate) struct Maker {
    worker: Arc<Work>,
    _guard: WorkerGuard<Making, Ask, Done, JobQueue<Ask, Done>>,
    along: Arc<Along>,
    /// Whether what was asked for last was made where it was asked, there being no worker to
    /// wake the loop for it, and is yet to be taken.
    answered: Cell<bool>,
}

impl Maker {
    /// Have a worker make the scene by `pool`, and an engine drawing it on `device` in
    /// `context`, what it tells waking `set`.
    ///
    /// # Errors
    ///
    /// Why it could not be asked to.
    pub(crate) fn begin(
        (device, context): (&Device, &Arc<Context>),
        pool: &Arc<Pool>,
        set: u64,
    ) -> Result<Self, &'static str> {
        const NO_ROOM: &str = "there is no memory to make the scene in";
        let along = Arc::new(Along {
            share: AtomicU32::new(0),
            wake: WorkerWake::create(),
        });
        // Unheard, it is only not told how far along that is.
        let _ = app::watch_wake(set, &along.wake, ALONG_TOKEN);
        let making = Making {
            device: device.clone(),
            context: Arc::clone(context),
            pool: Arc::clone(pool),
            along: Arc::clone(&along),
            passes: None,
        };
        let worker = Worker::queued(work, making, WorkerWake::create(), ASKED);
        let worker = Arc::new(worker.map_err(|_| NO_ROOM)?);
        app::start_worker(APP_NAME, &worker, set, MAKER_TOKEN, "scene");
        let answered = worker.submit(Ask::All).map_err(|_| NO_ROOM)?;
        Ok(Self {
            _guard: WorkerGuard::new(&worker),
            worker,
            along,
            answered: Cell::new(answered),
        })
    }

    /// Take its wakes off `set`, where it is to be heard no more.
    pub(crate) fn unwatch(&self, set: u64) {
        app::unwatch_wake(set, &self.along.wake);
        app::unwatch_wake(set, self.worker.wake());
    }

    /// How much of the scene is made.
    pub(crate) const fn along(&self) -> &Arc<Along> {
        &self.along
    }

    /// Take its wake, where `woken` says the loop's wait reported it.
    pub(crate) fn heard(&self, woken: bool) {
        if woken {
            self.worker.wake().drain();
        }
    }

    /// What has come of the next thing asked for, once anything has.
    pub(crate) fn done(&self) -> Option<Done> {
        self.answered.set(false);
        self.worker.collect()
    }

    /// Whether something has with nothing to wake the loop for it.
    pub(crate) fn answered(&self) -> bool {
        self.answered.get()
    }

    /// Ask for images to draw frames `extent` pixels across and down in.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where there is no room to ask.
    pub(crate) fn targets(&self, extent: (u32, u32)) -> Result<(), Error> {
        self.ask(Ask::Targets(extent))
    }

    /// Have `gone` let go of: a round trip to the device's driver for each of its images.
    pub(crate) fn let_go(&self, gone: Option<Box<Targets>>) {
        if gone.is_some() {
            // Refused, they are let go here.
            let _ = self.ask(Ask::LetGo(gone));
        }
    }

    fn ask(&self, ask: Ask) -> Result<(), Error> {
        let answered = self.worker.submit_as(ask, Admit::BoundElseOwn);
        let answered = answered.map_err(|_| Error::OutOfMemory)?;
        self.answered.set(self.answered.get() | answered);
        Ok(())
    }
}
