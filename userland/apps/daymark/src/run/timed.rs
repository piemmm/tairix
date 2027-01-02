//! `daymark --time`: each GPU timed over the journey, in no window.

use tairix_abi::Errno;
use tairix_daymark::gpu::Engine;
use tairix_daymark::record;
use tairix_daymark::scene::{Fineness, Scene};
use tairix_daymark::timing::{Rate, Timer, Untimed, PARTED, SIZES, STRETCHES};
use tairix_gpu::timing::{Millis, HEADING};
use tairix_gpu::Error;
use tairix_parallel::{JobRunner, Serial};
use tairix_procinfo::{gpus_served, online_cpus, IpcTransport};
use tairix_rt::io::write_stdout_line;
use tairix_rt::{ClockDelay, LogSink};
use tairix_window::app;
use tairix_window::gpu::on_gpu;
use tairix_window::swapchain::{image_format, FRAMES};

use crate::app::{undrawn, REGION};
use crate::program::{APP_NAME, EXIT_NO_GPU, EXIT_NO_SCENE, EXIT_UNPRINTED};

/// Why frames are timed no further.
enum Stopped {
    /// What was to be printed was not taken.
    Unprinted(Errno),
    /// A frame could not be drawn, or worked out.
    Untimed(Untimed),
}

impl From<Errno> for Stopped {
    fn from(errno: Errno) -> Self {
        Self::Unprinted(errno)
    }
}

impl From<Untimed> for Stopped {
    fn from(why: Untimed) -> Self {
        Self::Untimed(why)
    }
}

impl From<Error> for Stopped {
    fn from(error: Error) -> Self {
        Self::Untimed(error.into())
    }
}

/// Time each GPU that draws the demo over every size and stretch, and the cores over what a
/// frame asks of them, each printed and recorded as it is known. A GPU that cannot, or cannot
/// at a size, says why, and the rest go on.
pub(crate) fn time() -> i32 {
    timed().unwrap_or_else(|errno| {
        let why = format_args!("the times could not be printed ({errno})");
        app::fail(APP_NAME, EXIT_UNPRINTED, why)
    })
}

fn timed() -> Result<i32, Errno> {
    let served = match gpus_served(&IpcTransport) {
        Ok(served) if served.is_empty() => {
            return Ok(undrawn(EXIT_NO_GPU, "no GPU is served"));
        }
        Ok(served) => served,
        Err(why) => {
            let why = format_args!("the served GPUs could not be listed ({why:?})");
            return Ok(undrawn(EXIT_NO_GPU, why));
        }
    };
    let online = online_cpus(&IpcTransport);
    let pool = app::pool_across(APP_NAME, online, "working out the scene");
    let (scene, stock) = match Scene::new(Fineness::SHOWN, &pool, &mut |_| ()) {
        Ok(made) => made,
        Err(why) => return Ok(app::fail(APP_NAME, EXIT_NO_SCENE, why)),
    };
    let timer = Timer {
        scene: &scene,
        runner: &pool,
        clock: &ClockDelay,
    };
    write_stdout_line(HEADING)?;
    let runners: [(usize, &dyn JobRunner); 2] = [(1, &Serial), (online, &pool)];
    for (cores, runner) in runners.into_iter().take(online.min(2)) {
        match timer.working(SIZES[0], STRETCHES[0], runner) {
            Ok(took) => {
                record::worked(&LogSink, cores, STRETCHES[0], took);
                write_stdout_line(format_args!("working a frame out, cores {cores}: {took}"))?;
            }
            Err(why) => return Ok(app::fail(APP_NAME, EXIT_NO_SCENE, why)),
        }
    }
    let mut drawn = false;
    for gpu in &served {
        let node = gpu.node;
        let found = on_gpu(gpu, REGION, |on| {
            Engine::new(on, image_format(FRAMES)?, &stock)
        });
        let mut found = match found {
            Ok(found) => found,
            Err(why) => {
                let why = format_args!("gpu {node} cannot draw the demo: {why}");
                app::report(APP_NAME, why);
                continue;
            }
        };
        for size in SIZES {
            match over(node, &mut found.made, &timer, size) {
                Ok(()) => drawn = true,
                Err(Stopped::Unprinted(errno)) => return Err(errno),
                Err(Stopped::Untimed(why)) => {
                    let (width, height) = size;
                    let why = format_args!("gpu {node} did not draw {width}x{height}: {why}");
                    app::report(APP_NAME, why);
                    break;
                }
            }
        }
    }
    Ok(if drawn {
        0
    } else {
        undrawn(EXIT_NO_GPU, "no GPU draws the demo")
    })
}

/// Time `engine`, on the GPU of hardware node `node`, over all of the journey at `size`,
/// saying each time as it is known, and then how often frames came over all of it.
fn over(
    node: u32,
    engine: &mut Engine,
    timer: &Timer<'_>,
    size: (u32, u32),
) -> Result<(), Stopped> {
    engine.fit(engine.passes().targets(size)?);
    let canvas = engine.passes().canvas(size)?;
    let (mut frames, mut took) = (0, 0);
    for stretch in STRETCHES {
        let timing = timer.stretch(engine, (canvas.view(), size), stretch)?;
        record::timed(&LogSink, node, &timing);
        write_stdout_line(format_args!("gpu {node}: {timing}"))?;
        frames += timing.drawn.0;
        took += timing.drawn.1;
    }
    if size == SIZES[0] {
        for stretch in PARTED.map(|at| STRETCHES[at]) {
            let name = stretch.name;
            write_stdout_line(format_args!("gpu {node}: each part of a frame of {name}:"))?;
            for (part, ns) in timer.parts(engine, (canvas.view(), size), stretch)? {
                record::part_timed(&LogSink, node, stretch, (part, ns));
                write_stdout_line(format_args!("  {} {}", part.name(), Millis(ns)))?;
            }
        }
    }
    let (width, height) = size;
    let rate = Rate::of((frames, took));
    write_stdout_line(format_args!(
        "gpu {node}: {width}x{height} over them all: {rate}"
    ))?;
    Ok(())
}
