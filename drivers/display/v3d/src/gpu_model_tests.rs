//! The model held to its own rules: each breach it is to catch caught, and
//! each knob misbehaving as it says, so an engine test passing on the model
//! proves what it claims.

use tairix_gpu::testing::draw::{Drawn, Scene, SceneDraw, ScenePass};
use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ClearValue, ColourTarget, CompareOp, DepthStencilState, Format,
    Load,
};

use super::*;
use crate::cl::shader::{Asked, ShaderRecord, SHADER_RECORD_WORDS};
use crate::cl::{
    ClipperXy, Configuration, DepthDirection, GenericTileList, RenderConfig, Rendering,
    ShaderState, Stages, MAX_PACKET_BYTES, WRITER_BYTES,
};
use crate::compile::tests::admitted_text;
use crate::csd::count_config;
use crate::engine::tests::{rig_with, Rig, DEADLINE};
use crate::engine::{arena_tiles, clean_caches, invalidate, kick_binning, kick_dispatch};
use crate::frame::{CHUNK_BYTES, TEXEL_BYTES};
use crate::kept::TileMemory;
use crate::lists::{Lists, Span};
use crate::program::{Threads, PROPAGATES_NANS};
use crate::scene_tests::{covered, replacing, whole};
use crate::transfer::{
    write_lists, Source, TransferFrame, ARENA_BYTES, LISTS_OFFSET, OVERFLOW_BYTES,
    TILE_ALLOC_BYTES, TILE_ALLOC_OFFSET, TILE_STATE_OFFSET,
};

/// The bytes a bench's fill covers: one row of texels.
const FILLED: usize = 4096;

/// A device address no carve of a bench's domain holds: its carves lie at
/// the top of its reach.
const NOWHERE: u32 = 0x1000;

/// The word starting a program there.
fn from_nowhere() -> u32 {
    ProgramWord {
        code: NOWHERE,
        threads: Threads::Four,
        single_segment: false,
    }
    .bits()
    .expect("an instruction's boundary")
}

/// A GPU out of reset with a context's domain current, the context's arena
/// and a page to fill carved into it.
struct Bench {
    model: Model,
    windows: ModelWindows,
    domain: ModelDomain,
    arena: ModelCarve,
    target: ModelCarve,
}

fn bench() -> Bench {
    let model = Model::new();
    model.work().expect("the clock works");
    let windows = model.reset(None).expect("out of reset");
    let (domain, _) = model.domain(64 << 20).expect("a domain");
    let arena = model
        .carve(&domain, ARENA_BYTES as usize, DmaAccess::ReadWrite)
        .expect("an arena");
    let target = model
        .carve(&domain, FILLED, DmaAccess::ReadWrite)
        .expect("memory");
    model.select(Some(&domain)).expect("current");
    Bench {
        model,
        windows,
        domain,
        arena,
        target,
    }
}

impl Bench {
    /// The lists of a fill of `word` over the bytes at `dst`, written into
    /// the arena.
    fn lists(&self, dst: u32, word: u32) -> Lists {
        let texels = u32::try_from(FILLED).expect("small") / TEXEL_BYTES;
        let frame = TransferFrame::new(texels, 1, dst, Source::Word(word)).expect("a frame");
        write_lists(&frame, &self.arena, &mut [0; WRITER_BYTES]).expect("written")
    }

    /// Render `lists`' frame, the caches invalidated first.
    fn render(&mut self, lists: Lists) {
        invalidate(&mut self.windows).expect("invalidated");
        self.windows
            .write(regs::CLE_CT1QBA, lists.render.0)
            .expect("based");
        self.windows
            .write(regs::CLE_CT1QEA, lists.render.1)
            .expect("rendering");
    }

    /// Start binning `lists`' frame into the arena's tile memory.
    fn bin(&mut self, lists: Lists) {
        let tiles = arena_tiles(self.arena.address()).expect("within reach");
        self.bin_into(tiles, lists.bin);
    }

    /// Start binning the list `bin` into `tiles`, the caches invalidated first.
    fn bin_into(&mut self, tiles: TileMemory, bin: Span) {
        invalidate(&mut self.windows).expect("invalidated");
        kick_binning(&mut self.windows, tiles, bin).expect("binning");
    }

    /// Bin and render a fill of `word` over the target, each answer taken as it
    /// is given, as the engine does on a GPU answering each job at once.
    fn fill(&mut self, word: u32) {
        let lists = self.lists(self.target.address(), word);
        self.bin(lists);
        self.taken();
        self.render(lists);
        self.taken();
    }

    /// The answers given, taken.
    fn taken(&mut self) -> u32 {
        let served = self.status() & regs::INT_SERVED;
        self.windows
            .write(regs::CTL_INT_CLR, served)
            .expect("cleared");
        served
    }

    /// Start binning `lists` with `tile_alloc` bytes of tile memory, the
    /// caches as they are.
    fn bin_raw(&mut self, lists: Lists, tile_alloc: u32) {
        let at = |offset| self.arena.address() + offset;
        for (reg, value) in [
            (regs::CLE_CT0QMA, at(TILE_ALLOC_OFFSET)),
            (regs::CLE_CT0QMS, tile_alloc),
            (regs::CLE_CT0QTS, at(TILE_STATE_OFFSET) | regs::QTS_ENABLE),
            (regs::CLE_CT0QBA, lists.bin.0),
            (regs::CLE_CT0QEA, lists.bin.1),
        ] {
            self.windows.write(reg, value).expect("written");
        }
    }

    /// Give the binner `OVERFLOW_BYTES` of overflow pool at `pool`.
    fn give_pool(&mut self, pool: u32) {
        self.windows.write(regs::PTB_BPOA, pool).expect("written");
        self.windows
            .write(regs::PTB_BPOS, OVERFLOW_BYTES)
            .expect("written");
    }

    /// The GPU reset, its windows given back first.
    fn reset(self) -> Self {
        let Self {
            model,
            windows,
            domain,
            arena,
            target,
        } = self;
        let windows = model.reset(Some(windows)).expect("reset");
        Self {
            model,
            windows,
            domain,
            arena,
            target,
        }
    }

    fn status(&self) -> u32 {
        self.windows.read(regs::CTL_INT_STS).expect("read")
    }

    fn target_holds(&self, word: u32) -> bool {
        let mut bytes = [0; FILLED];
        self.target.read(0, &mut bytes).expect("read");
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .all(|texel| u32::from_le_bytes(*texel) == word)
    }
}

/// The bench drives the GPU as the engine does, breaking nothing.
#[test]
fn the_bench_s_fill_lands_breaking_nothing() {
    let mut bench = bench();
    let lists = bench.lists(bench.target.address(), 7);
    bench.bin(lists);
    assert_eq!(bench.taken(), regs::INT_FLDONE);
    bench.render(lists);
    assert_eq!(bench.taken(), regs::INT_FRDONE);
    assert!(bench.target_holds(7));
    assert_eq!(bench.model.counts().frames, 1);
    assert_eq!(bench.model.breaches(), []);
}

#[test]
fn a_register_touched_while_held_or_through_windows_given_back_is_a_breach() {
    let model = Model::new();
    let unmapped = ModelWindows {
        generation: 0,
        state: Arc::clone(&model.state),
    };
    assert_eq!(
        unmapped.read(regs::HUB_IDENT1),
        Err(DriverError::DeviceFault)
    );
    assert_eq!(model.breaches(), [Breach::Unmapped], "held from the load");

    let Bench { model, windows, .. } = bench();
    let stale = ModelWindows {
        generation: windows.generation,
        state: Arc::clone(&model.state),
    };
    let _fresh = model.reset(Some(windows)).expect("reset");
    assert_eq!(stale.read(regs::CTL_INT_STS), Err(DriverError::DeviceFault));
    assert_eq!(model.breaches(), [Breach::Unmapped]);
}

/// Work starts on caches invalidated since what ended last wrote, and since the CPU last
/// wrote anything it reads: once serves everything started until either writes again, and
/// what the CPU writes of another job's memory beside it is nothing to it.
#[test]
fn a_job_started_on_caches_not_invalidated_is_a_breach() {
    let stale = |then: fn(&mut Bench)| {
        let mut bench = bench();
        let lists = bench.lists(bench.target.address(), 1);
        kick_dispatch(&mut bench.windows, one_workgroup_from_nowhere()).expect("kicked");
        then(&mut bench);
        bench.bin_raw(lists, TILE_ALLOC_BYTES);
        bench.model.breaches().contains(&Breach::StaleCaches)
    };
    assert!(!stale(|_| ()), "what one start was invalidated for");
    // Its own list, written again as it was.
    assert!(stale(|bench| {
        let mut first = [0];
        let at = LISTS_OFFSET as usize;
        bench.arena.read(at, &mut first).expect("read");
        bench.arena.write(at, &first).expect("written");
    }));
    assert!(!stale(|bench| bench
        .target
        .write(0, &[1])
        .expect("written")));
    let ended = |bench: &mut Bench| assert_eq!(bench.taken(), regs::INT_CSDDONE);
    assert!(stale(ended));
}

#[test]
fn a_switch_from_a_domain_its_job_left_dirty_is_a_breach() {
    let mut bench = bench();
    bench.fill(1);
    let (other, _) = bench.model.domain(64 << 20).expect("a domain");
    bench.model.select(Some(&other)).expect("switched");
    assert_eq!(bench.model.breaches(), [Breach::DirtySwitch]);
}

#[test]
fn a_list_of_what_no_packet_encodes_is_a_breach() {
    let mut bench = bench();
    let start = bench.arena.address();
    bench
        .arena
        .write(LISTS_OFFSET as usize, &[0xff; 64])
        .expect("written");
    let lists = Lists {
        bin: (start, start + 64),
        ..Lists::default()
    };
    bench.bin(lists);
    assert_eq!(bench.model.breaches(), [Breach::List]);
}

#[test]
fn a_rendering_over_no_binning_is_a_breach() {
    let mut bench = bench();
    let lists = bench.lists(bench.target.address(), 1);
    bench.render(lists);
    assert_eq!(bench.model.breaches(), [Breach::Unbinned]);
}

#[test]
fn an_access_no_carve_holds_is_a_breach() {
    let mut bench = bench();
    let lists = bench.lists(NOWHERE, 1);
    bench.bin(lists);
    bench.render(lists);
    assert!(bench.model.breaches().contains(&Breach::Unreached));
    assert!(bench.target_holds(0), "nothing else written");
}

#[test]
fn a_binner_short_of_tile_memory_or_given_a_pool_it_cannot_reach_is_a_breach() {
    let mut short = bench();
    let lists = short.lists(short.target.address(), 1);
    invalidate(&mut short.windows).expect("invalidated");
    short.bin_raw(lists, 0);
    assert_eq!(short.model.breaches(), [Breach::TileMemory]);

    let mut pooled = bench();
    pooled.model.set(Knobs {
        out_of_memory: 1,
        ..Knobs::default()
    });
    let lists = pooled.lists(pooled.target.address(), 1);
    pooled.bin(lists);
    assert_eq!(pooled.status() & regs::INT_OUTOMEM, regs::INT_OUTOMEM);
    pooled.give_pool(NOWHERE);
    assert_eq!(pooled.model.breaches(), [Breach::TileMemory]);
}

/// A binning started while its binner holds the pool an earlier binning was
/// given is a breach, even where the pool is taken back before a late GPU
/// runs it; one the engine starts holds none.
#[test]
fn a_binning_started_holding_an_earlier_binning_s_pool_is_a_breach() {
    for late in [false, true] {
        let mut bench = bench();
        bench.model.set(Knobs {
            late,
            out_of_memory: 1,
            ..Knobs::default()
        });
        let lists = bench.lists(bench.target.address(), 2);
        bench.bin(lists);
        bench.model.deliver();
        assert_eq!(bench.taken(), regs::INT_OUTOMEM, "late: {late}");
        let pool = bench.arena.address() + crate::transfer::OVERFLOW_OFFSET;
        bench.give_pool(pool);
        bench.model.deliver();
        assert_eq!(bench.taken(), regs::INT_FLDONE, "late: {late}");
        bench.model.set(Knobs {
            late,
            ..Knobs::default()
        });
        invalidate(&mut bench.windows).expect("invalidated");
        bench.bin_raw(lists, TILE_ALLOC_BYTES);
        bench
            .windows
            .write(regs::PTB_BPOS, 0)
            .expect("taken back too late");
        bench.model.deliver();
        assert_eq!(bench.model.breaches(), [Breach::StalePool], "late: {late}");
        assert_eq!(bench.taken(), regs::INT_FLDONE, "late: {late}");

        bench.bin(lists);
        bench.model.deliver();
        assert_eq!(bench.model.breaches(), [Breach::StalePool], "late: {late}");
    }
}

#[test]
fn a_domain_ended_holding_memory_or_current_on_a_running_gpu_is_a_breach() {
    let holding = bench();
    assert_eq!(
        holding.model.end_domain(&holding.domain),
        Err(DriverError::Busy)
    );
    assert_eq!(holding.model.breaches(), [Breach::EndRefused]);

    let Bench {
        model,
        domain,
        arena,
        target,
        windows: _windows,
    } = bench();
    drop((arena, target));
    assert_eq!(model.end_domain(&domain), Err(DriverError::Busy));
    assert_eq!(model.breaches(), [Breach::EndRefused], "current");
}

#[test]
fn a_reset_with_windows_kept_is_refused_as_a_breach() {
    let bench = bench();
    let refused = bench.model.reset(None).expect_err("refused");
    assert_eq!((refused.reason, refused.reset), (DriverError::Busy, false));
    assert_eq!(bench.model.breaches(), [Breach::WindowsKept]);
    assert!(
        bench.windows.read(regs::CTL_INT_STS).is_ok(),
        "the windows still map"
    );
}

#[test]
fn a_job_started_with_no_context_s_domain_current_is_a_breach() {
    let mut bench = bench();
    bench.model.select(None).expect("the grant's");
    bench.fill(1);
    assert!(bench.model.breaches().contains(&Breach::NoDomain));
}

#[test]
fn a_job_started_with_the_clock_resting_is_a_breach() {
    let mut bench = bench();
    bench.model.rest().expect("rested");
    bench.fill(1);
    assert_eq!(bench.model.breaches(), [Breach::Unpaced, Breach::Unpaced]);
}

#[test]
fn a_reset_before_the_clock_was_asked_to_work_is_a_breach() {
    let model = Model::new();
    let _windows = model.reset(None).expect("reset");
    assert_eq!(model.breaches(), [Breach::Unclocked]);
}

#[test]
fn windows_the_kernel_will_not_take_back_are_kept_and_given_back_after() {
    let Bench { model, windows, .. } = bench();
    model.set(Knobs {
        keep_windows: 1,
        ..Knobs::default()
    });
    let refused = model.reset(Some(windows)).expect_err("refused");
    assert_eq!((refused.reason, refused.reset), (DriverError::Busy, false));
    let kept = refused.kept.expect("kept");
    assert!(kept.read(regs::CTL_INT_STS).is_ok(), "still mapped");
    let fresh = model.reset(Some(kept)).expect("given back, then reset");
    assert!(fresh.read(regs::CTL_INT_STS).is_ok());
    assert_eq!(model.counts().resets, 2);
    assert_eq!(model.breaches(), []);
}

#[test]
fn a_hold_refused_leaves_the_domain_current_and_the_gpu_running() {
    let Bench {
        model,
        windows,
        domain,
        arena,
        target,
    } = bench();
    model.set(Knobs {
        refuse_holds: 1,
        ..Knobs::default()
    });
    model.raise_stray(regs::INT_FRDONE);
    let refused = model.reset(Some(windows)).expect_err("refused");
    assert_eq!(
        (refused.reason, refused.reset, refused.kept.is_none()),
        (DriverError::OutOfMemory, false, true)
    );
    assert!(model.raised(), "never held, the GPU runs on");
    drop((arena, target));
    assert_eq!(
        model.end_domain(&domain),
        Err(DriverError::Busy),
        "still current"
    );
    let _windows = model.reset(None).expect("reset");
    assert_eq!(model.end_domain(&domain), Ok(()));
    assert_eq!(model.breaches(), [], "no window was mapped to end it on");
}

#[test]
fn a_reset_refused_once_held_leaves_the_gpu_held_with_no_domain_current() {
    let Bench {
        model,
        windows,
        domain,
        arena,
        target,
    } = bench();
    model.set(Knobs {
        refuse_resets: 1,
        stop_switches: true,
        ..Knobs::default()
    });
    model.raise_stray(regs::INT_FRDONE);
    let refused = model.reset(Some(windows)).expect_err("refused");
    assert_eq!(
        (refused.reason, refused.reset),
        (DriverError::DeviceFault, false)
    );
    assert!(!model.raised(), "held");
    assert_eq!(model.select(Some(&domain)), Ok(()), "none stopped");
    model.select(None).expect("the grant's");
    drop((arena, target));
    assert_eq!(model.end_domain(&domain), Ok(()));
    assert_eq!(model.counts().resets, 1, "the bench's alone answered");
}

#[test]
fn a_settle_refused_refuses_the_first_write_after_the_reset() {
    let Bench { model, windows, .. } = bench();
    model.set(Knobs {
        refuse_settles: 1,
        ..Knobs::default()
    });
    let mut windows = model.reset(Some(windows)).expect("reset");
    assert_eq!(
        windows.write(regs::CTL_INT_CLR, regs::INT_ALL),
        Err(DriverError::DeviceFault)
    );
    assert_eq!(windows.write(regs::CTL_INT_CLR, regs::INT_ALL), Ok(()));
    assert_eq!(model.breaches(), []);
}

/// A late GPU runs each job only once delivered: it reads a list as the list
/// then stands, writes nothing before and answers only then. The CPU reaching
/// what a job in hand does is a breach.
#[test]
fn a_late_gpu_runs_each_job_only_once_delivered() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 3);
    bench.bin(lists);
    assert_eq!(bench.status() & regs::INT_SERVED, 0, "not yet binned");
    assert!(!bench.model.raised());
    assert!(bench.model.deliver());
    assert!(bench.model.raised());
    assert_eq!(bench.taken(), regs::INT_FLDONE);
    bench.render(lists);
    assert!(!bench.target_holds(3), "nothing rendered yet");
    assert_eq!(
        bench.lists(bench.target.address(), 9).render,
        lists.render,
        "a fill of another word, its list where the first lay"
    );
    assert_eq!(bench.model.breaches(), [], "nothing run yet");
    assert!(bench.model.deliver());
    assert_eq!(bench.model.breaches(), [Breach::Beside]);
    assert_eq!(bench.taken(), regs::INT_FRDONE);
    assert!(!bench.model.deliver(), "nothing more");
    assert!(bench.target_holds(9), "the list as it stood once delivered");
    assert_eq!(bench.model.breaches(), [Breach::Beside]);
}

/// A rendering run before its binning renders over nothing that binning wrote.
#[test]
fn a_late_rendering_kicked_before_its_binning_ran_is_unbinned() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    bench.fill(3);
    assert!(bench.model.deliver_from(&[Queue::Renderer]));
    assert_eq!(bench.model.breaches(), [Breach::Unbinned]);
    assert!(!bench.target_holds(3));
}

/// The binner and the dispatcher queue apart: work on each waits to be
/// delivered, neither queued over the other, a binning's resumption with its
/// pool included.
#[test]
fn a_late_gpu_s_binner_and_dispatcher_queue_apart() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        out_of_memory: 1,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 3);
    bench.bin(lists);
    kick_dispatch(&mut bench.windows, one_workgroup_from_nowhere()).expect("kicked");
    assert_eq!(bench.model.breaches(), [], "nothing run yet");
    assert!(bench.model.deliver());
    assert_eq!(
        bench.status() & regs::INT_SERVED,
        regs::INT_OUTOMEM | regs::INT_CSDDONE
    );
    bench
        .windows
        .write(regs::CTL_INT_CLR, regs::INT_SERVED)
        .expect("cleared");
    let pool = bench.arena.address() + crate::transfer::OVERFLOW_OFFSET;
    bench.give_pool(pool);
    kick_dispatch(&mut bench.windows, one_workgroup_from_nowhere()).expect("kicked");
    assert!(bench.model.deliver());
    assert_eq!(
        bench.status() & regs::INT_SERVED,
        regs::INT_FLDONE | regs::INT_CSDDONE
    );
    assert_eq!(bench.model.counts().dispatches, 2);
    assert_eq!(bench.model.counts().overflows, 1);
    assert!(!bench.model.breaches().contains(&Breach::Requeued));
}

/// A late binner resumes with its overflow pool only once delivered,
/// reaching the pool as it then stands, the pool let go while it waits a
/// breach of its own; a pool given while no binning waits, or a pool of none,
/// resumes nothing.
#[test]
fn a_late_binner_resumes_with_its_pool_only_once_delivered() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        out_of_memory: 1,
        ..Knobs::default()
    });
    let past = OVERFLOW_BYTES as usize + LIST_PREFETCH_BYTES;
    let pool = bench
        .model
        .carve(&bench.domain, past, DmaAccess::ReadWrite)
        .expect("a pool");
    bench.give_pool(pool.address());
    let lists = bench.lists(bench.target.address(), 3);
    bench.bin(lists);
    assert!(bench.model.deliver());
    assert_eq!(bench.status() & regs::INT_SERVED, regs::INT_OUTOMEM);
    bench
        .windows
        .write(regs::CTL_INT_CLR, regs::INT_OUTOMEM)
        .expect("cleared");
    bench.windows.write(regs::PTB_BPOS, 0).expect("written");
    assert!(!bench.model.deliver(), "a pool of none resumes nothing");
    bench.give_pool(pool.address());
    assert_eq!(bench.model.counts().overflows, 0, "not yet resumed");
    drop(pool);
    assert!(bench.model.deliver());
    assert_eq!(bench.status() & regs::INT_SERVED, regs::INT_FLDONE);
    assert_eq!(bench.model.counts().overflows, 1);
    assert_eq!(
        bench.model.breaches(),
        [Breach::BusyRelease, Breach::TileMemory]
    );
}

/// A carve of the current domain let go while the GPU runs — what a late GPU
/// has not run, or a job hung — is a breach until a reset stops it; one of a
/// domain not current, or let go once the GPU has run all it was given, is
/// none.
#[test]
fn a_carve_of_the_current_domain_let_go_while_the_gpu_runs_is_a_breach() {
    for knobs in [
        Knobs {
            late: true,
            ..Knobs::default()
        },
        Knobs {
            hang: true,
            ..Knobs::default()
        },
    ] {
        let mut bench = bench();
        bench.model.set(knobs);
        let (other, _) = bench.model.domain(64 << 20).expect("a domain");
        let elsewhere = bench
            .model
            .carve(&other, FILLED, DmaAccess::ReadWrite)
            .expect("memory");
        let spare = bench
            .model
            .carve(&bench.domain, FILLED, DmaAccess::ReadWrite)
            .expect("memory");
        let lists = bench.lists(bench.target.address(), 1);
        bench.bin(lists);
        drop(elsewhere);
        assert_eq!(bench.model.breaches(), [], "{knobs:?}: another domain's");
        drop(spare);
        assert_eq!(bench.model.breaches(), [Breach::BusyRelease], "{knobs:?}");
        let Bench { model, target, .. } = bench.reset();
        drop(target);
        assert_eq!(model.breaches(), [Breach::BusyRelease], "{knobs:?}: reset");
    }
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    let spare = bench
        .model
        .carve(&bench.domain, FILLED, DmaAccess::ReadWrite)
        .expect("memory");
    let lists = bench.lists(bench.target.address(), 1);
    bench.bin(lists);
    assert!(bench.model.deliver());
    drop(spare);
    assert_eq!(bench.model.breaches(), [], "run all it was given");
}

#[test]
fn stopped_traffic_refuses_switches_and_hangs_jobs_until_a_reset() {
    let mut bench = bench();
    bench.model.set(Knobs {
        stop_switches: true,
        ..Knobs::default()
    });
    assert_eq!(
        bench.model.select(Some(&bench.domain)),
        Err(DriverError::DeviceFault)
    );
    bench.fill(4);
    assert!(!bench.model.deliver());
    assert_eq!(bench.status() & regs::INT_SERVED, 0, "never answered");
    assert!(bench.target_holds(0));

    let mut bench = bench.reset();
    bench
        .model
        .select(Some(&bench.domain))
        .expect("switched after the reset");
    bench.fill(4);
    assert!(bench.target_holds(4));
}

#[test]
fn a_binning_given_its_pool_with_its_traffic_stopped_never_resumes() {
    let mut bench = bench();
    bench.model.set(Knobs {
        out_of_memory: 1,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 3);
    bench.bin(lists);
    assert_eq!(bench.status() & regs::INT_SERVED, regs::INT_OUTOMEM);
    bench
        .windows
        .write(regs::CTL_INT_CLR, regs::INT_OUTOMEM)
        .expect("cleared");
    bench.model.set(Knobs {
        out_of_memory: 1,
        stop_switches: true,
        ..Knobs::default()
    });
    let pool = bench.arena.address() + crate::transfer::OVERFLOW_OFFSET;
    bench.give_pool(pool);
    assert_eq!(bench.status() & regs::INT_SERVED, 0, "never answered");
    assert_eq!(bench.model.counts().overflows, 0);
}

#[test]
fn a_hung_job_is_never_answered() {
    let mut bench = bench();
    bench.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 2);
    bench.bin(lists);
    assert!(!bench.model.deliver());
    assert_eq!(bench.status() & regs::INT_SERVED, 0);
}

#[test]
fn a_binning_asks_for_its_pool_as_often_as_told() {
    let mut bench = bench();
    bench.model.set(Knobs {
        out_of_memory: 2,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 5);
    bench.bin(lists);
    let pool = bench.arena.address() + crate::transfer::OVERFLOW_OFFSET;
    for ask in 0..2 {
        assert_eq!(
            bench.status() & regs::INT_SERVED,
            regs::INT_OUTOMEM,
            "ask {ask}"
        );
        bench
            .windows
            .write(regs::CTL_INT_CLR, regs::INT_OUTOMEM)
            .expect("cleared");
        bench.give_pool(pool);
    }
    assert_eq!(bench.status() & regs::INT_SERVED, regs::INT_FLDONE);
    assert_eq!(bench.model.counts().overflows, 2);
    assert_eq!(bench.model.breaches(), []);
}

#[test]
fn a_stuck_cache_never_finishes_a_clean() {
    let bench = bench();
    bench.model.set(Knobs {
        stuck_cache: true,
        ..Knobs::default()
    });
    let busy = bench.windows.read(regs::CTL_L2TCACTL).expect("read");
    assert_eq!(busy, regs::L2TCACTL_L2TFLS | regs::L2TCACTL_TMUWCF);
}

#[test]
fn a_clock_refusal_is_answered_as_many_times_as_told() {
    let model = Model::new();
    model.set(Knobs {
        refuse_paces: 1,
        ..Knobs::default()
    });
    assert_eq!(model.work(), Err(DriverError::DeviceFault));
    assert_eq!(model.work().map(|rates| rates.own_hz), Ok(MOST_HZ));
    assert_eq!((model.counts().raises, model.counts().rests), (1, 0));
    let _windows = model.reset(None).expect("reset");
    assert_eq!(model.breaches(), [], "a refused ask still asked");
}

#[test]
fn the_line_raises_only_what_the_mask_lets_through() {
    let mut bench = bench();
    assert!(!bench.model.masks_served_alone());
    for (reg, value) in [
        (regs::CTL_INT_MSK_SET, regs::INT_ALL & !regs::INT_SERVED),
        (regs::CTL_INT_MSK_CLR, regs::INT_SERVED),
    ] {
        bench.windows.write(reg, value).expect("written");
    }
    assert!(bench.model.masks_served_alone());
    bench.model.raise_stray(1 << 3);
    assert!(!bench.model.raised(), "masked");
    bench.model.raise_stray(regs::INT_FRDONE);
    assert!(bench.model.raised());
}

#[test]
fn a_pause_passes_its_time_on_the_clock() {
    let model = Model::new();
    let before = model.now_ns();
    model.pause(500);
    assert_eq!(model.now_ns(), before + 501, "each reading moves it on too");
    assert_eq!(model.counts().pauses, 1);
}

/// A domain reaches what it was asked in whole pages, and one holding no
/// page above the first, or past the GPU's addresses, is refused.
#[test]
fn a_domain_reaches_only_what_it_was_asked() {
    let model = Model::new();
    let (domain, _) = model.domain(4 * PAGE + 1).expect("a domain");
    let top = model
        .carve(&domain, PAGE_SIZE, DmaAccess::ReadWrite)
        .expect("a page");
    assert_eq!(u64::from(top.address()), 3 * PAGE, "rounded down to a page");
    assert!(model.domain(DEVICE_ADDRESSES).is_ok());
    for refused in [2 * PAGE - 1, DEVICE_ADDRESSES + PAGE] {
        assert!(
            matches!(model.domain(refused), Err(DriverError::OutOfRange)),
            "{refused:#x}"
        );
    }
}

/// Carves land as the kernel places them: each a power of two of pages
/// aligned to its size, the highest free first, a freed block taken again,
/// and never the block holding address 0.
#[test]
fn carves_are_placed_highest_first_aligned_to_their_blocks() {
    let page = u32::try_from(PAGE).expect("a page is a device address");
    let page_len = PAGE_SIZE;
    let model = Model::new();
    let (domain, _) = model.domain(0x100_0000).expect("a domain");
    let one = model
        .carve(&domain, page_len, DmaAccess::ReadWrite)
        .expect("a page");
    let three = model
        .carve(&domain, 3 * page_len, DmaAccess::ReadWrite)
        .expect("three pages");
    let gap = model
        .carve(&domain, 1, DmaAccess::ReadWrite)
        .expect("a byte");
    assert_eq!(one.address(), 0x100_0000 - page);
    assert_eq!(
        three.address(),
        0x100_0000 - 8 * page,
        "a block of four, below the first"
    );
    assert_eq!(
        gap.address(),
        0x100_0000 - 2 * page,
        "the highest free page"
    );
    drop(one);
    let again = model
        .carve(&domain, page_len, DmaAccess::ReadWrite)
        .expect("a page");
    assert_eq!(again.address(), 0x100_0000 - page, "taken again");
    for carve in [&three, &gap, &again] {
        let len = u32::try_from(carve.len()).expect("a carve within the domain");
        let block = len.div_ceil(page).next_power_of_two() * page;
        assert_eq!(carve.address() % block, 0, "aligned to its block");
    }

    let (small, _) = model.domain(2 * PAGE).expect("a domain");
    let only = model
        .carve(&small, 1, DmaAccess::ReadWrite)
        .expect("its one page");
    assert_eq!(only.address(), page);
    assert!(
        matches!(
            model.carve(&small, 1, DmaAccess::ReadWrite),
            Err(DriverError::OutOfMemory)
        ),
        "never the page holding address 0"
    );
    assert_eq!(model.carved_at().len(), 4);
}

impl Bench {
    /// A compute job's TMU store of `word` at `address`, as one running
    /// writes it: the caches invalidated and the job begun first.
    fn tmu_store(&mut self, address: u32, word: u32) {
        invalidate(&mut self.windows).expect("invalidated");
        let mut state = self.model.state.lock();
        state.kick();
        Qpus {
            state: &mut state,
            tile: None,
        }
        .store(address, word)
        .expect("reached");
    }
}

/// A compute job configured as the driver never configures one — a count of
/// none, an id offset, packing or batches out of step, floats not propagating
/// NaNs — is a breach, runs nothing and is answered all the same; one
/// configured as it does runs, here from memory nothing holds.
#[test]
fn a_compute_job_configured_as_the_driver_never_configures_one_is_a_breach() {
    let packing = Packing::of(1, false).expect("packed");
    let good = [
        count_config(1),
        count_config(1),
        count_config(1),
        packing.config(),
        0,
        from_nowhere(),
        NOWHERE,
    ];
    let breakings: [fn(&mut [u32; 7]); 5] = [
        |config| config[0] = 0,
        |config| config[1] |= 3,
        |config| config[3] ^= 2 << 8,
        |config| config[4] += 1,
        |config| config[5] &= !PROPAGATES_NANS,
    ];
    for breaking in breakings {
        let mut config = good;
        breaking(&mut config);
        let mut bench = bench();
        kick_dispatch(&mut bench.windows, config).expect("kicked");
        assert_eq!(bench.model.breaches(), [Breach::Dispatch], "{config:x?}");
        assert_eq!(bench.model.counts().dispatches, 0, "{config:x?}");
        assert!(bench.model.raised(), "{config:x?}: answered");
    }
    let mut bench = bench();
    kick_dispatch(&mut bench.windows, good).expect("kicked");
    assert_eq!(bench.model.counts().dispatches, 1);
    let breaches = bench.model.breaches();
    assert!(
        breaches.contains(&Breach::Unreached)
            && matches!(breaches.last(), Some(Breach::Qpu(_)))
            && !breaches.contains(&Breach::Dispatch),
        "{breaches:?}"
    );
}

/// A late GPU reads nothing of a queued compute job until it is delivered,
/// and a second queued before the first has run is a breach.
#[test]
fn a_late_compute_job_runs_once_delivered_and_one_queued_over_it_is_a_breach() {
    let config = one_workgroup_from_nowhere();
    let late = || {
        let bench = bench();
        bench.model.set(Knobs {
            late: true,
            ..Knobs::default()
        });
        bench
    };
    let mut bench = late();
    kick_dispatch(&mut bench.windows, config).expect("kicked");
    assert_eq!(bench.model.counts().dispatches, 0);
    assert_eq!(bench.model.breaches(), [], "nothing read yet");
    assert!(bench.model.deliver(), "answered");
    assert_eq!(bench.model.counts().dispatches, 1);
    assert!(bench.model.breaches().contains(&Breach::Unreached));

    let mut bench = late();
    kick_dispatch(&mut bench.windows, config).expect("kicked");
    kick_dispatch(&mut bench.windows, config).expect("kicked");
    assert_eq!(bench.model.breaches(), [Breach::Requeued]);
}

/// A hold stops the GPU's traffic, so a late compute job queued before it
/// never runs, even where the reset it was held for is refused.
#[test]
fn a_late_compute_job_queued_before_a_hold_never_runs() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        refuse_resets: 1,
        ..Knobs::default()
    });
    kick_dispatch(&mut bench.windows, one_workgroup_from_nowhere()).expect("kicked");
    let Bench { model, windows, .. } = bench;
    model.reset(Some(windows)).expect_err("refused once held");
    assert!(!model.deliver(), "nothing ran to answer");
    assert_eq!(model.counts().dispatches, 0);
    assert_eq!(model.breaches(), []);
}

/// The queued configuration of one workgroup whose program and uniforms lie
/// nowhere the GPU reaches.
fn one_workgroup_from_nowhere() -> [u32; 7] {
    [
        count_config(1),
        count_config(1),
        count_config(1),
        Packing::of(1, false).expect("packed").config(),
        0,
        from_nowhere(),
        NOWHERE,
    ]
}

/// A TMU store to memory the GPU only reads is dropped, as the MMU aborts
/// it, and the job runs on; one to memory it writes lands, its line dirty.
#[test]
fn a_tmu_store_to_memory_the_gpu_only_reads_is_dropped_as_a_breach() {
    let mut bench = bench();
    let code = bench
        .model
        .carve(&bench.domain, 4096, DmaAccess::Read)
        .expect("memory the GPU only reads");
    bench.tmu_store(code.address(), 7);
    bench.tmu_store(bench.target.address(), 9);
    assert_eq!(bench.model.breaches(), [Breach::ReadOnly]);
    let mut word = [0u8; 4];
    code.read(0, &mut word).expect("read");
    assert_eq!(word, [0; 4], "dropped");
    let state = bench.model.state.lock();
    let dirty = |carve: &ModelCarve| state.dirty((carve.domain, carve.address.into()), 0, 4);
    assert!(dirty(&bench.target) && !dirty(&code));
}

/// A flush of the L2T writes back what the TMU wrote but for what its combiner
/// still holds, which only a clean does; a clear loses all it holds, a breach.
#[test]
fn a_flush_leaves_what_the_combiner_holds_and_a_clear_loses_it() {
    let mut bench = bench();
    let lines = COMBINED_LINES + 1;
    for line in (0..).take(lines) {
        bench.tmu_store(bench.target.address() + line * LINE_BYTES, 9);
    }
    invalidate(&mut bench.windows).expect("invalidated");
    let dirty = |bench: &Bench| -> Vec<bool> {
        let state = bench.model.state.lock();
        let carve = (bench.target.domain, bench.target.address.into());
        let line = LINE_BYTES as usize;
        (0..lines)
            .map(|at| state.dirty(carve, at * line, line))
            .collect()
    };
    let held: Vec<bool> = (0..lines).map(|at| at > 0).collect();
    assert_eq!(dirty(&bench), held, "all but the first");
    clean_caches(&bench.model, &mut bench.windows).expect("cleaned");
    assert_eq!(dirty(&bench), vec![false; lines]);
    assert_eq!(bench.model.breaches(), []);

    bench.tmu_store(bench.target.address(), 9);
    let clear = regs::L2TCACTL_L2TFLS | L2TCACTL_CLEAR;
    bench
        .windows
        .write(regs::CTL_L2TCACTL, clear)
        .expect("written");
    assert_eq!(bench.model.breaches(), [Breach::Discarded]);
    assert_eq!(dirty(&bench), vec![false; lines], "lost");
}

/// Tile memory in a carve of its own.
fn tiles_in(carve: &ModelCarve) -> TileMemory {
    TileMemory {
        lists: carve.address(),
        list_bytes: TILE_ALLOC_BYTES,
        state: carve.address() + TILE_ALLOC_BYTES,
    }
}

/// A binning reading what a rendering beside it writes is a breach whichever
/// runs first, as the CPU reading it is before or after it runs; once its answer
/// is taken neither is.
#[test]
fn work_reaching_what_other_work_in_hand_writes_is_a_breach_in_either_order() {
    use Queue::{Binner, Renderer};
    enum Then {
        Binned([Queue; 2]),
        ReadBefore,
        ReadAfter,
        Taken,
    }
    for (what, then, beside) in [
        ("binned first", Then::Binned([Binner, Renderer]), true),
        ("rendered first", Then::Binned([Renderer, Binner]), true),
        ("read before", Then::ReadBefore, true),
        ("read after", Then::ReadAfter, true),
        ("taken", Then::Taken, false),
    ] {
        let mut bench = bench();
        bench.model.set(Knobs {
            late: true,
            ..Knobs::default()
        });
        let apart = bench
            .model
            .carve(&bench.domain, ARENA_BYTES as usize, DmaAccess::ReadWrite)
            .expect("tile memory");
        let lists = bench.lists(bench.target.address(), 7);
        bench.bin(lists);
        bench.model.deliver();
        bench.taken();
        // The same binning list, where the fill lands.
        let (start, end) = lists.bin;
        let mut list = vec![0; (end - start) as usize];
        let from = (start - bench.arena.address()) as usize;
        bench.arena.read(from, &mut list).expect("read");
        bench.target.write(0, &list).expect("written");
        let at = bench.target.address();
        let there = (at, at + (end - start));
        bench.render(lists);
        let mut word = [0; 4];
        match then {
            Then::Binned(queues) => {
                bench.bin_into(tiles_in(&apart), there);
                bench.model.deliver_from(&queues);
            }
            Then::ReadBefore => {
                bench.target.read(0, &mut word).expect("read");
                bench.model.deliver();
            }
            Then::ReadAfter => {
                bench.model.deliver();
                bench.target.read(0, &mut word).expect("read");
            }
            Then::Taken => {
                bench.model.deliver();
                bench.taken();
                bench.target.read(0, &mut word).expect("read");
                bench.target.write(0, &list).expect("written");
                bench.bin_into(tiles_in(&apart), there);
                bench.model.deliver();
            }
        }
        let breaches = bench.model.breaches();
        assert_eq!(breaches.contains(&Breach::Beside), beside, "{what}");
        if !beside {
            assert_eq!(breaches, [], "{what}");
        }
    }
}

/// Only its context's discard line is any work's to reach beside any other.
#[test]
fn the_discard_line_alone_is_any_work_s_to_reach() {
    let bench = bench();
    let state = bench.model.state.lock();
    let discards = |carve: &ModelCarve, at: u32| {
        let reached = state.reach(carve.address + at, 4).expect("held");
        reached.is_discarded()
    };
    for (at, discarded) in [
        (DISCARD_OFFSET, true),
        (DISCARD_OFFSET + LINE_BYTES - 4, true),
        (DISCARD_OFFSET - 4, false),
        (DISCARD_OFFSET + LINE_BYTES, false),
    ] {
        assert_eq!(discards(&bench.arena, at), discarded, "{at:#x}");
    }
    assert!(!discards(&bench.target, 0));
}

/// A GPU of an order of its own runs one queue as it is delivered, and now and
/// then one as it is looked at, each order drawn from its seed alone.
#[test]
fn a_gpu_of_its_own_order_runs_one_queue_at_a_time_as_its_seed_says() {
    let order = |seed| {
        let mut bench = bench();
        bench.model.set(Knobs {
            order: Some(seed),
            ..Knobs::default()
        });
        let mut ran = Vec::new();
        for _ in 0..16 {
            let lists = bench.lists(bench.target.address(), 7);
            bench.bin(lists);
            kick_dispatch(&mut bench.windows, one_workgroup_from_nowhere()).expect("kicked");
            while !bench.model.waiting_queues().is_empty() {
                let looked = bench.taken();
                bench.model.deliver();
                ran.push((looked, bench.taken()));
            }
        }
        ran
    };
    let first = order(1);
    assert_eq!(first, order(1), "the seed's own");
    assert_ne!(first, order(2));
    for (at, both) in first.iter().enumerate() {
        let (looked, delivered) = *both;
        assert!(looked.count_ones() <= 1, "{at}");
        assert!(delivered.count_ones() <= 2, "{at}");
    }
    let looked = first.iter().filter(|(looked, _)| *looked != 0).count();
    assert!(looked > 0 && looked < first.len(), "{looked} as looked at");
}

/// An engine given a nudge it has not seen answers at once; one parked on the
/// model stays parked until the next nudge wakes it.
#[test]
fn a_nudge_wakes_an_engine_parked_on_the_model_and_one_given_answers_at_once() {
    extern crate std;
    use std::sync::mpsc;
    use std::time::Duration;

    let model = Model::new();
    model.nudge();
    assert_eq!(model.await_nudge(0), 1);
    let (said, heard) = mpsc::channel();
    let parked = std::thread::spawn({
        let model = model.clone();
        move || {
            let _ = said.send(model.await_nudge(1));
        }
    });
    assert_eq!(
        heard.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "still parked"
    );
    model.nudge();
    assert_eq!(heard.recv_timeout(Duration::from_secs(60)), Ok(2));
    parked.join().expect("the engine ends");
}

/// What the TMU wrote, reached by the CPU or the control list executor before
/// the caches are cleaned, is a breach each time, a line at a time; cleaned,
/// it is not.
#[test]
fn memory_the_tmu_wrote_reached_before_a_clean_is_a_breach() {
    let mut bench = bench();
    bench.tmu_store(bench.target.address(), 9);
    let mut word = [0u8; 4];
    bench
        .target
        .read(LINE_BYTES as usize, &mut word)
        .expect("read");
    assert_eq!(bench.model.breaches(), [], "a line it did not write");
    bench.target.read(0, &mut word).expect("read");
    assert_eq!(
        bench.model.breaches(),
        [Breach::Uncleaned],
        "the CPU's read"
    );
    let held = bench.model.state.lock().bytes_at(bench.target.address(), 4);
    assert_eq!(held, Ok(9u32.to_le_bytes().to_vec()));
    assert_eq!(
        bench.model.breaches(),
        [Breach::Uncleaned, Breach::Uncleaned],
        "the executor's"
    );
    clean_caches(&bench.model, &mut bench.windows).expect("cleaned");
    bench.target.read(0, &mut word).expect("read");
    assert_eq!(u32::from_le_bytes(word), 9);
    assert_eq!(bench.model.breaches().len(), 2, "none once cleaned");
}

/// The binner reports what it was given and did not take: a frame binning
/// nothing takes its tiles' first blocks, a chunk at a time.
#[test]
fn the_binner_reports_the_bytes_it_was_given_and_left() {
    let mut bench = bench();
    bench.fill(7);
    let left = TILE_ALLOC_BYTES - CHUNK_BYTES;
    assert_eq!(bench.model.register(regs::PTB_BPCS), left);
    bench.model.set(Knobs {
        out_of_memory: 1,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 7);
    bench.bin(lists);
    bench.give_pool(bench.arena.address() + crate::transfer::OVERFLOW_OFFSET);
    let left = left + OVERFLOW_BYTES;
    assert_eq!(bench.model.register(regs::PTB_BPCS), left);
    assert_eq!(bench.model.breaches(), []);
}

/// The executor fetches past the end of every list it runs, so one ending its
/// memory is a breach, as is memory for tiles' lists ending its own.
#[test]
fn a_list_with_nothing_past_it_to_fetch_is_a_breach() {
    let lists_at_the_end = |past: usize| {
        let mut bench = bench();
        let lists = bench.lists(bench.target.address(), 1);
        let (start, end) = lists.bin;
        let mut list = vec![0; (end - start) as usize];
        let from = (start - bench.arena.address()) as usize;
        bench.arena.read(from, &mut list).expect("read");
        let carve = bench
            .model
            .carve(&bench.domain, list.len() + past, DmaAccess::Read)
            .expect("memory");
        carve.write(0, &list).expect("written");
        let start = carve.address();
        let bin = (start, start + (end - lists.bin.0));
        bench.bin(Lists { bin, ..lists });
        bench.model.breaches()
    };
    assert_eq!(lists_at_the_end(LIST_PREFETCH_BYTES), []);
    assert_eq!(
        lists_at_the_end(LIST_PREFETCH_BYTES - 4),
        [Breach::Unreached]
    );

    let mut bench = bench();
    let short = bench
        .model
        .carve(
            &bench.domain,
            TILE_ALLOC_BYTES as usize,
            DmaAccess::ReadWrite,
        )
        .expect("memory");
    let tiles = TileMemory {
        lists: short.address(),
        ..arena_tiles(bench.arena.address()).expect("within reach")
    };
    let lists = bench.lists(bench.target.address(), 1);
    bench.bin_into(tiles, lists.bin);
    assert_eq!(bench.model.breaches(), [Breach::TileMemory]);
}

/// A flat fragment stage, its colour what its target blends.
const PAINTED: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %colour
OpExecutionMode %main OriginUpperLeft
OpDecorate %colour Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%float = OpTypeFloat 32
%v4 = OpTypeVector %float 4
%po4 = OpTypePointer Output %v4
%colour = OpVariable %po4 Output
%half = OpConstant %float 0.5
%shade = OpConstantComposite %v4 %half %half %half %half
%main = OpFunction %void None %fn
%entry = OpLabel
OpStore %colour %shade
OpReturn
OpFunctionEnd
"#;

/// A frame the driver wrote and binned nothing of yet: a triangle over a
/// tile, blended into what its target held and nearer than a depth cleared,
/// so every part of it is read by something.
struct Written {
    rig: Rig,
    _drawn: Drawn<'static>,
}

/// Where the binner's work and the renderer's are queued.
const BINNER: usize = 0;
const RENDERER: usize = 1;

impl Written {
    fn new() -> Self {
        const OVER: Blend = Blend {
            source_color: BlendFactor::SourceAlpha,
            destination_color: BlendFactor::OneMinusSourceAlpha,
            color: BlendOp::Add,
            source_alpha: BlendFactor::One,
            destination_alpha: BlendFactor::OneMinusSourceAlpha,
            alpha: BlendOp::Add,
        };
        const TARGETS: [ColourTarget; 1] = [ColourTarget {
            blend: Some(OVER),
            ..replacing(Format::Rgba8Unorm)
        }];
        const FAR: Load = Load::Clear(ClearValue::DepthStencil {
            depth: 1.0,
            stencil: 0,
        });
        let extent = [32, 32];
        let mut rig = rig_with(Knobs {
            late: true,
            ..Knobs::default()
        });
        let context = rig.context();
        let scene = Scene {
            extent,
            samples: 1,
            colour: &[(Format::Rgba8Unorm, false)],
            depth_stencil: Some(Format::Depth32Float),
            passes: vec![ScenePass {
                loads: &[Load::Keep],
                depth_load: FAR,
                stencil_load: FAR,
                area: whole(extent),
                resolves: true,
                draws: vec![SceneDraw {
                    depth_stencil: Some(DepthStencilState {
                        format: Format::Depth32Float,
                        depth_compare: CompareOp::Less,
                        depth_write: true,
                        stencil: None,
                    }),
                    ..covered(admitted_text(PAINTED), &[], extent, &TARGETS)
                }],
                copied: &[],
            }],
        };
        let drawn = scene.draw(&context, DEADLINE).expect("submitted");
        rig.step();
        assert_eq!(rig.model.breaches(), []);
        Self { rig, _drawn: drawn }
    }

    /// The list on `queue`, its packets as `edit` leaves them.
    fn edit(&mut self, queue: usize, edit: impl FnOnce(&mut Vec<Packet>)) {
        let mut state = self.rig.model.state.lock();
        let list = match state.queued[queue].as_ref().expect("queued") {
            Kicked::Bin { list, .. } | Kicked::Render { list, .. } => *list,
            _ => panic!("no list"),
        };
        let edited = state.rewrite(list, edit);
        match state.queued[queue].as_mut().expect("queued") {
            Kicked::Bin { list, .. } | Kicked::Render { list, .. } => *list = edited,
            _ => panic!("no list"),
        }
    }

    /// The list each tile runs, its packets as `edit` leaves them.
    fn edit_tile(&mut self, edit: impl FnOnce(&mut Vec<Packet>)) {
        let mut each = None;
        self.edit(RENDERER, |packets| {
            each = packets.iter().find_map(|packet| match packet {
                Packet::GenericTileList(list) => Some(*list),
                _ => None,
            });
        });
        let GenericTileList { start, end } = each.expect("a tile's list");
        let edited = self.rig.model.state.lock().rewrite((start, end), edit);
        self.edit(RENDERER, |packets| {
            for packet in packets {
                if let Packet::GenericTileList(list) = packet {
                    (list.start, list.end) = edited;
                }
            }
        });
    }

    /// The shader record its draw names, as `edit` leaves it.
    fn edit_record(&mut self, edit: impl FnOnce(&mut ShaderRecord)) {
        let mut at = None;
        self.edit(BINNER, |packets| {
            at = packets.iter().find_map(|packet| match packet {
                Packet::ShaderState(ShaderState(at)) => Some(*at),
                _ => None,
            });
        });
        let at = at.expect("a record");
        let mut state = self.rig.model.state.lock();
        let bytes = state
            .bytes_at(at, SHADER_RECORD_WORDS as u64 * 4)
            .expect("held");
        let mut words = [0; SHADER_RECORD_WORDS];
        for (word, bytes) in words.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        let mut record = ShaderRecord::unpack(words).expect("a record");
        edit(&mut record);
        let words = record.pack().expect("packed");
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        state.put(at, &bytes);
    }

    /// Bin it, answering once it waits to be rendered.
    fn bin(&mut self) {
        assert!(self.rig.model.deliver());
        self.rig.step();
    }

    /// The rules running the rest of it breaks.
    fn breaches(mut self) -> Vec<Breach> {
        self.rig.settle();
        self.rig.model.breaches()
    }
}

impl State {
    /// `bytes` written over what lies at `at`.
    fn put(&mut self, at: Address, bytes: &[u8]) {
        let reached = self.reach(at, bytes.len() as u64).expect("held");
        reached.bytes.lock()[reached.at..reached.at + bytes.len()].copy_from_slice(bytes);
    }

    /// The list `list` rewritten where it lies, no longer than it was.
    fn rewrite(&mut self, list: Span, edit: impl FnOnce(&mut Vec<Packet>)) -> Span {
        let (start, end) = list;
        let mut packets = self.packets(start, end).expect("a list");
        edit(&mut packets);
        let mut bytes = Vec::new();
        for packet in packets {
            let mut out = [0; MAX_PACKET_BYTES];
            let len = packet.encode(&mut out).expect("encoded");
            bytes.extend_from_slice(&out[..len]);
        }
        let len = u32::try_from(bytes.len()).expect("short");
        assert!(len <= end - start, "no longer than it was");
        self.put(start, &bytes);
        (start, start + len)
    }
}

#[test]
fn a_frame_written_and_left_alone_breaks_nothing() {
    let mut frame = Written::new();
    frame.edit(BINNER, |_| {});
    frame.edit_record(|_| {});
    frame.bin();
    frame.edit_tile(|_| {});
    assert_eq!(frame.breaches(), []);
}

/// Everything a draw reads must be stated for it: each of a list's packets
/// left out in turn is missed, but those of what the draw has none of.
#[test]
fn a_draw_reading_what_no_packet_stated_is_a_breach() {
    let mut stating = Vec::new();
    Written::new().edit(BINNER, |packets| {
        stating.extend((4..packets.len() - 2).filter(|&at| {
            // A triangle filled reads no line's width or point's size.
            !matches!(packets[at], Packet::LineWidth(_) | Packet::PointSize(_))
        }));
    });
    assert!(stating.len() > 12, "{stating:?}");
    for at in stating {
        let mut frame = Written::new();
        let mut left_out = None;
        frame.edit(BINNER, |packets| left_out = Some(packets.remove(at)));
        assert_eq!(frame.breaches(), [Breach::Unstated], "{left_out:?}");
    }
}

/// A change to a shader record, and what it makes of it.
type Edit = (&'static str, fn(&mut ShaderRecord));

/// A shader record asking for what its draw or the VPM does not give is a
/// breach.
#[test]
fn a_record_no_draw_of_the_driver_s_has_is_a_breach() {
    let edits: [Edit; 4] = [
        ("more varyings than there are", |record| {
            record.varyings = 65;
        }),
        ("a point's size of a triangle", |record| {
            record.asked = record.asked.with(Asked::POINT_SIZE);
        }),
        ("late tests with no depth", |record| {
            record.asked = record.asked.with(Asked::LATE_TESTS);
        }),
        ("batches past half the VPM", |record| {
            record.coordinate.sectors = 14;
        }),
    ];
    for (what, edit) in edits {
        let mut frame = Written::new();
        frame.edit_record(edit);
        assert_eq!(frame.breaches(), [Breach::Record], "{what}");
    }
}

/// A vertex stage putting a vertex otherwise than its viewport does, or
/// leaving a row the hardware reads unwritten, is a breach.
#[test]
fn a_vertex_put_otherwise_than_its_viewport_does_is_a_breach() {
    let mut moved = Written::new();
    moved.edit(BINNER, |packets| {
        for packet in packets {
            if let Packet::ClipperXy(ClipperXy { half_width, .. }) = packet {
                *half_width *= 2.0;
            }
        }
    });
    assert_eq!(moved.breaches(), [Breach::Vertex]);

    let mut unwritten = Written::new();
    unwritten.edit_record(|record| record.coordinate.stage = record.vertex.stage);
    assert_eq!(unwritten.breaches(), [Breach::Vertex]);

    // Half its viewport's width, in the vertex stage's stream alone.
    let mut apart = Written::new();
    let mut stream = 0;
    apart.edit_record(|record| stream = record.vertex.stage.uniforms);
    apart.bin();
    {
        let mut state = apart.rig.model.state.lock();
        let words = state.bytes_at(stream, 64).expect("held");
        let half = 4096.0f32.to_bits().to_le_bytes();
        let at = words.chunks(4).position(|word| word == half);
        let at = stream + 4 * u32::try_from(at.expect("a width")).expect("near");
        state.put(at, &2048.0f32.to_bits().to_le_bytes());
    }
    assert_eq!(apart.breaches(), [Breach::Vertex]);
}

/// A fragment program that writes no depth its record says tests its samples
/// is a breach.
#[test]
fn a_fragment_tested_otherwise_than_its_record_says_is_a_breach() {
    let mut frame = Written::new();
    frame.edit_record(|record| {
        record.asked = record
            .asked
            .with(Asked::WRITES_DEPTH)
            .with(Asked::LATE_TESTS);
    });
    assert_eq!(frame.breaches(), [Breach::Fragment]);
}

/// A depth tested against, or a target blended into and stored, holding what a
/// tile before it left there is a breach each time.
#[test]
fn a_tile_buffer_read_or_stored_stale_is_a_breach() {
    let stale = |unloaded: bool| {
        let mut frame = Written::new();
        frame.bin();
        frame.edit(RENDERER, |packets| {
            packets.retain(|packet| *packet != Packet::ClearTileBuffers);
        });
        if unloaded {
            frame.edit_tile(|packets| packets.retain(|packet| !matches!(packet, Packet::Load(_))));
        }
        let breaches = frame.breaches();
        assert!(breaches.iter().all(|breach| *breach == Breach::Tile));
        breaches.len()
    };
    let depths = stale(false);
    assert!(depths > 0);
    assert!(stale(true) > depths, "and its target's");
}

/// The early depth buffer used in a frame that has none, taking depths of a
/// draw it is not used for, or going the way that hides what passes, is a
/// breach.
#[test]
fn an_early_depth_buffer_hiding_what_the_tests_pass_is_a_breach() {
    for early in [None, Some(DepthDirection::Greater)] {
        let mut frame = Written::new();
        frame.bin();
        frame.edit(RENDERER, |packets| {
            for packet in packets {
                if let Packet::RenderConfig(RenderConfig::Frame(Rendering {
                    early_depth, ..
                })) = packet
                {
                    *early_depth = early;
                }
            }
        });
        let breaches = frame.breaches();
        assert!(!breaches.is_empty(), "{early:?}");
        let hides = |breach: &Breach| *breach == Breach::EarlyDepth;
        assert!(breaches.iter().all(hides), "{early:?}: {breaches:?}");
    }
    let mut frame = Written::new();
    frame.edit(BINNER, |packets| {
        for packet in packets {
            if let Packet::Configuration(Configuration { stages, .. }) = packet {
                *stages = stages.without(Stages::EARLY_DEPTH);
            }
        }
    });
    assert_eq!(frame.breaches(), [Breach::EarlyDepth]);
}
