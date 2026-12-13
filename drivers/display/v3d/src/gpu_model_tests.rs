//! The model held to its own rules: each breach it is to catch caught, and
//! each knob misbehaving as it says, so an engine test passing on the model
//! proves what it claims.

use super::*;
use crate::engine::{invalidate, kick_binning};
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
        .carve(&domain, ARENA_BYTES as usize)
        .expect("an arena");
    let target = model.carve(&domain, FILLED).expect("memory");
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

    /// Bin and render a fill of `word` over the target, as the engine does.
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
    pooled
        .windows
        .write(regs::PTB_BPOA, NOWHERE)
        .expect("written");
    pooled
        .windows
        .write(regs::PTB_BPOS, OVERFLOW_BYTES)
        .expect("written");
    assert_eq!(pooled.model.breaches(), [Breach::TileMemory]);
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

#[test]
fn a_late_gpu_raises_its_answers_only_once_delivered() {
    let mut bench = bench();
    bench.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    bench.fill(3);
    assert_eq!(bench.status() & regs::INT_SERVED, 0, "not yet");
    assert!(!bench.model.raised());
    assert!(bench.model.deliver());
    assert!(bench.model.raised());
    assert_eq!(
        bench.status() & regs::INT_SERVED,
        regs::INT_FLDONE | regs::INT_FRDONE
    );
    assert!(!bench.model.deliver(), "nothing more");
    assert!(bench.target_holds(3));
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
        bench.windows.write(regs::PTB_BPOA, pool).expect("written");
        bench
            .windows
            .write(regs::PTB_BPOS, OVERFLOW_BYTES)
            .expect("written");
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
    let top = model.carve(&domain, PAGE_SIZE).expect("a page");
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
    let one = model.carve(&domain, page_len).expect("a page");
    let three = model.carve(&domain, 3 * page_len).expect("three pages");
    let gap = model.carve(&domain, 1).expect("a byte");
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
    let again = model.carve(&domain, page_len).expect("a page");
    assert_eq!(again.address(), 0x100_0000 - page, "taken again");
    for carve in [&three, &gap, &again] {
        let len = u32::try_from(carve.len()).expect("a carve within the domain");
        let block = len.div_ceil(page).next_power_of_two() * page;
        assert_eq!(carve.address() % block, 0, "aligned to its block");
    }

    let (small, _) = model.domain(2 * PAGE).expect("a domain");
    let only = model.carve(&small, 1).expect("its one page");
    assert_eq!(only.address(), page);
    assert!(
        matches!(model.carve(&small, 1), Err(DriverError::OutOfMemory)),
        "never the page holding address 0"
    );
    assert_eq!(model.carved_at().len(), 4);
}
