//! `wintersun --time`: each engine timed over the reference scene, in no window.

use alloc::format;
use alloc::vec::Vec;

use tairix_gpu::timing::HEADING;
use tairix_procinfo::{gpus_served, online_cpus, IpcTransport};
use tairix_rt::io::{Stdout, Write};
use tairix_rt::{ClockDelay, LogSink};
use tairix_window::app;
use tairix_wintersun_app::timing::{Look, Timer, Timing, SIZES};
use tairix_wintersun_app::{record, reference};

use crate::drawn::engine_on;
use crate::program::{reference_stage, APP_NAME, EXIT_NO_SCENE};

/// Time each GPU that can draw the game, then the CPU, over every size and look: each
/// printed and recorded as it is known. A GPU that cannot says why, and the rest go on.
pub(crate) fn time() -> i32 {
    let online = online_cpus(&IpcTransport);
    let pool = app::pool_across(APP_NAME, online, "drawing the reference scene");
    let (mut world, motion) = match reference_stage(&pool) {
        Ok(stage) => stage,
        Err(code) => return code,
    };
    let undrawn = |why: &dyn core::fmt::Display| {
        let why = format_args!("the reference scene could not be drawn: {why}");
        app::fail(APP_NAME, EXIT_NO_SCENE, why)
    };
    let Ok(clips) = motion.clips() else {
        return undrawn(&"its figures' motions could not be built");
    };
    // No loop hears of the machine's memory here, so what there is now is asked once.
    let _ = tairix_procinfo::pressure::refresh();
    let mut tiles = reference::cache(tairix_rt::pressure::gauge());
    let mut timer = Timer {
        world: &mut world,
        clips: &clips,
        tiles: &mut tiles,
        runner: &pool,
        clock: &ClockDelay,
    };
    let views = || {
        SIZES
            .into_iter()
            .flat_map(|size| Look::ALL.map(|look| (size, look)))
    };

    let gpus = gpus_served(&IpcTransport).unwrap_or_else(|why| {
        let why = format_args!("the served GPUs could not be listed ({why:?}); the CPU is timed");
        app::report(APP_NAME, why);
        Vec::new()
    });
    say(HEADING);
    for gpu in &gpus {
        let node = gpu.node;
        let mut ready = match engine_on(gpu) {
            Ok(ready) => ready,
            Err(why) => {
                app::report(
                    APP_NAME,
                    format_args!("gpu {node} cannot draw the game: {why}"),
                );
                continue;
            }
        };
        for (size, look) in views() {
            match timer.device(&mut ready.made, size, look) {
                Ok(timing) => tell(&format!("gpu {node}"), Some(node), &timing),
                Err(why) => {
                    let (width, height) = size;
                    app::report(
                        APP_NAME,
                        format_args!("gpu {node} did not draw {width}x{height}: {why}"),
                    );
                    break;
                }
            }
        }
    }
    let cpu = format!("cpu, {online} core{}", if online == 1 { "" } else { "s" });
    for (size, look) in views() {
        match timer.software(size, look) {
            Ok(timing) => tell(&cpu, None, &timing),
            Err(why) => return undrawn(&why),
        }
    }
    0
}

/// Print and record what `engine`, the GPU of hardware node `node` or the CPU, took.
fn tell(engine: &str, node: Option<u32>, timing: &Timing) {
    record::timed(&LogSink, node, timing);
    say(&format!("{engine}: {timing}"));
}

fn say(line: &str) {
    // Each time is recorded too, which says it where no one reads this.
    let _ = Stdout.write_all(format!("{line}\n").as_bytes());
}
