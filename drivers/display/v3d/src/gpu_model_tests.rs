//! The model held to its own rules: each breach it is to catch caught, and
//! each knob misbehaving as it says, so an engine test passing on the model
//! proves what it claims.

use super::*;
use crate::csd::{count_config, program_config};
use crate::engine::{clean_caches, invalidate, kick_binning, kick_dispatch};
use crate::transfer::{
    write_lists, Lists, Source, TransferFrame, ARENA_BYTES, LISTS_BYTES, LISTS_OFFSET,
    OVERFLOW_BYTES, TILE_ALLOC_BYTES, TILE_ALLOC_OFFSET, TILE_STATE_OFFSET,
};

/// The bytes a bench's fill covers: one row of texels.
const FILLED: usize = 4096;

/// A device address no carve of a bench's domain holds: its carves lie at
/// the top of its reach.
const NOWHERE: u32 = 0x1000;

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
    model.pace(true).expect("the clock works");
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
        let mut out = [0; LISTS_BYTES as usize];
        let lists = write_lists(&frame, self.arena.address(), &mut out).expect("lists");
        self.arena
            .write(LISTS_OFFSET as usize, &out[..lists.len])
            .expect("written");
        lists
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

    /// Bin and render a fill of `word` over the target back to back, as the
    /// engine does on a GPU answering each job at once.
    fn fill(&mut self, word: u32) {
        let lists = self.lists(self.target.address(), word);
        kick_binning(&mut self.windows, self.arena.address(), lists).expect("binning");
        self.render(lists);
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
    bench.fill(7);
    assert!(bench.target_holds(7));
    assert_eq!(
        bench.status() & regs::INT_SERVED,
        regs::INT_FLDONE | regs::INT_FRDONE
    );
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

#[test]
fn a_job_started_on_caches_not_invalidated_is_a_breach() {
    let mut bench = bench();
    let lists = bench.lists(bench.target.address(), 1);
    bench.bin_raw(lists, TILE_ALLOC_BYTES);
    assert_eq!(bench.model.breaches(), [Breach::StaleCaches]);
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
    kick_binning(&mut bench.windows, start, lists).expect("binning");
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    kick_binning(&mut pooled.windows, pooled.arena.address(), lists).expect("binning");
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
        kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
        bench.model.deliver();
        bench
            .windows
            .write(regs::CTL_INT_CLR, regs::INT_SERVED)
            .expect("cleared");
        let pool = bench.arena.address() + crate::transfer::OVERFLOW_OFFSET;
        bench.give_pool(pool);
        bench.model.deliver();
        assert_eq!(
            bench.status() & regs::INT_SERVED,
            regs::INT_FLDONE,
            "late: {late}"
        );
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

        kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    bench.model.pace(false).expect("rested");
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
/// then stands, writes nothing before and answers only then.
#[test]
fn a_late_gpu_runs_each_job_only_once_delivered() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    let lists = bench.lists(bench.target.address(), 3);
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
    assert_eq!(bench.status() & regs::INT_SERVED, 0, "not yet binned");
    assert!(!bench.model.raised());
    assert!(bench.model.deliver());
    assert!(bench.model.raised());
    assert_eq!(bench.status() & regs::INT_SERVED, regs::INT_FLDONE);
    bench.render(lists);
    assert!(!bench.target_holds(3), "nothing rendered yet");
    assert_eq!(
        bench.lists(bench.target.address(), 9).render,
        lists.render,
        "a fill of another word, its list where the first lay"
    );
    assert!(bench.model.deliver());
    assert_eq!(
        bench.status() & regs::INT_SERVED,
        regs::INT_FLDONE | regs::INT_FRDONE
    );
    assert!(!bench.model.deliver(), "nothing more");
    assert!(bench.target_holds(9), "the list as it stood once delivered");
    assert_eq!(bench.model.breaches(), []);
}

/// A rendering kicked before its binning has run renders over nothing that
/// binning wrote.
#[test]
fn a_late_rendering_kicked_before_its_binning_ran_is_unbinned() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    bench.fill(3);
    assert!(bench.model.deliver());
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    let pool = bench
        .model
        .carve(&bench.domain, OVERFLOW_BYTES as usize, DmaAccess::ReadWrite)
        .expect("a pool");
    bench.give_pool(pool.address());
    let lists = bench.lists(bench.target.address(), 3);
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
        kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    kick_binning(&mut bench.windows, bench.arena.address(), lists).expect("binning");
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
    assert_eq!(model.pace(true), Err(DriverError::DeviceFault));
    assert_eq!(model.pace(true), Ok(()));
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
        Qpus { state: &mut state }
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
    let packing = Packing::of(1).expect("packed");
    let good = [
        count_config(1),
        count_config(1),
        count_config(1),
        packing.config(),
        0,
        program_config(NOWHERE, Threads::Four, false),
        NOWHERE,
    ];
    let breakings: [fn(&mut [u32; 7]); 5] = [
        |config| config[0] = 0,
        |config| config[1] |= 3,
        |config| config[3] ^= 1 << 8,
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
        Packing::of(1).expect("packed").config(),
        0,
        program_config(NOWHERE, Threads::Four, false),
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
    let base = u64::from(bench.target.address());
    assert!(state.tmu_dirty.iter().any(|&(_, at)| at == base));
    assert!(!state
        .tmu_dirty
        .iter()
        .any(|&(_, at)| at == u64::from(code.address())));
}

/// The L2T dropped while it holds what the TMU wrote loses it, a breach;
/// cleaned first, it loses nothing.
#[test]
fn the_l2t_dropped_holding_what_the_tmu_wrote_is_a_breach() {
    let mut bench = bench();
    bench.tmu_store(bench.target.address(), 9);
    invalidate(&mut bench.windows).expect("invalidated");
    assert_eq!(bench.model.breaches(), [Breach::Discarded]);
    assert!(bench.model.state.lock().tmu_dirty.is_empty(), "lost");

    let mut bench = self::bench();
    bench.tmu_store(bench.target.address(), 9);
    clean_caches(&bench.model, &mut bench.windows).expect("cleaned");
    invalidate(&mut bench.windows).expect("invalidated");
    assert_eq!(bench.model.breaches(), []);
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
/// the caches are cleaned, is a breach each time; cleaned, it is not.
#[test]
fn memory_the_tmu_wrote_reached_before_a_clean_is_a_breach() {
    let mut bench = bench();
    bench.tmu_store(bench.target.address(), 9);
    let mut word = [0u8; 4];
    bench.target.read(0, &mut word).expect("read");
    assert_eq!(
        bench.model.breaches(),
        [Breach::Uncleaned],
        "the CPU's read"
    );
    let held = bench
        .model
        .state
        .lock()
        .read_bytes(Some(bench.target.address()), 4);
    assert_eq!(held, Some(9u32.to_le_bytes().to_vec()));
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
