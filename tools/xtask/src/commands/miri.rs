//! `cargo xtask miri` — run the workspace's `unsafe` cores under an
//! undefined-behaviour oracle.
//!
//! A test suite proves what a program computes; it cannot prove that a raw
//! pointer stayed in bounds, that a slot was initialised before it was read,
//! or that two `&mut` never aliased. Miri interprets the program and checks
//! exactly those, so it is the oracle the hand-written containers need and
//! the ordinary test matrix cannot be.
//!
//! The stage is deliberately narrow. Miri interprets every operation, so
//! pointing it at the whole workspace would cost hours and tell us nothing
//! about the crates that carry no `unsafe` at all. [`TARGETS`] therefore names
//! the crates whose safety rests on a hand-written `unsafe` core, and each of
//! those crates scales its own sweeps down under `cfg(miri)` — the wide input
//! search belongs to the ordinary and budgeted runs; this one is looking for
//! undefined behaviour, which one pass over each code path already exposes.
//!
//! Adding a crate here means adding a [`Target`], never teaching `ci` about it
//! directly.
//!
//! The stage builds for the **host**, so a port's `target_os = "none"` code is
//! never interpreted, and what the `tairix-arch-*` crates are enrolled for is
//! the portable `unsafe` core — the page-table walks, the initial-frame writes
//! — which every host interprets alike. A port that reaches a hardware
//! instruction from a *host* build instead aborts that crate's whole run with
//! "unsupported operation", and only on the machine whose architecture it
//! names: a developer on one arch and a runner on another do not agree.

use std::ffi::OsString;
use std::process::Command;

use crate::children::Children;
use crate::commands::filter::Filter;
use crate::commands::libtest::Account;
use crate::commands::parallel::{self, Job};
use crate::commands::seed;
use crate::{output_or_reason, Context};

/// Which of a crate's test targets the oracle interprets.
///
/// Isolation stays on for the whole stage (see [`MIRIFLAGS`]), so a test
/// that opens a file or reads the clock is not *failed* by the
/// interpreter — it is refused as an unsupported operation, taking the
/// whole crate's run down with it. A crate with such a test is scoped to
/// its own `--lib`, which is where its `unsafe` core lives anyway, rather
/// than weakening isolation for every other crate here.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Every test target the crate builds.
    AllTargets,
    /// The crate's `--lib` tests only, for the reason carried here.
    LibOnly(&'static str),
    /// The crate's `--lib` tests bar the modules or tests `skip` names, for
    /// the reason carried here.
    ///
    /// Budget or isolation only: what is skipped carries no `unsafe` and
    /// passes when it is run, so either what the interpreter would spend on
    /// it buys nothing the rest of the crate does not already prove, or it
    /// makes an operation the isolated stage refuses (a realtime clock read,
    /// a file opened). Skipping one that *reports* undefined behaviour would
    /// be dodging a finding, which the charter forbids.
    LibExcept {
        /// libtest `--skip` patterns.
        skip: &'static [&'static str],
        /// Why each skipped module costs the interpreter more than it tells
        /// it.
        reason: &'static str,
    },
    /// The crate's `--lib` tests within `modules` alone, for the reason
    /// carried here: a crate whose `unsafe` the compiler confines to those
    /// modules, whose own tests drive all of it.
    LibModules {
        /// The libtest filters naming the modules, `path::` and all; a test
        /// any of them matches runs.
        modules: &'static [&'static str],
        /// Why the rest of the library tells the interpreter nothing the
        /// modules' own tests do not.
        reason: &'static str,
    },
    /// The crate's integration test `name` alone (`--test <name>`), for the
    /// reason carried here: a crate whose library is dealt across cores
    /// enrols each integration test beside it, since one listing reports one
    /// test binary.
    Test {
        /// The integration test target.
        name: &'static str,
        /// Why it is enrolled apart from the library.
        reason: &'static str,
    },
}

impl Scope {
    /// Whether the run builds a single test binary, which is what sharding
    /// needs: a listing reports one binary's tests.
    #[cfg(test)]
    const fn is_one_binary(self) -> bool {
        !matches!(self, Self::AllTargets)
    }

    /// The test binary the run is confined to: the library, a named
    /// integration test, or `None` for every target the crate builds.
    #[cfg(test)]
    const fn binary(self) -> Option<&'static str> {
        match self {
            Self::AllTargets => None,
            Self::LibOnly(_) | Self::LibExcept { .. } | Self::LibModules { .. } => Some("lib"),
            Self::Test { name, .. } => Some(name),
        }
    }

    /// The libtest `--skip` patterns this scope excludes.
    const fn skip_patterns(self) -> &'static [&'static str] {
        match self {
            Self::AllTargets | Self::LibOnly(_) | Self::LibModules { .. } | Self::Test { .. } => {
                &[]
            }
            Self::LibExcept { skip, .. } => skip,
        }
    }

    /// The libtest filters this scope runs within, none for every test.
    const fn filters(self) -> &'static [&'static str] {
        match self {
            Self::LibModules { modules, .. } => modules,
            Self::AllTargets | Self::LibOnly(_) | Self::LibExcept { .. } | Self::Test { .. } => &[],
        }
    }

    /// Whether the scope names the tests it runs or skips, so a run in one
    /// process lists its binary first to check that each name still matches.
    const fn lists_first(self) -> bool {
        !self.filters().is_empty() || !self.skip_patterns().is_empty()
    }
}

/// How many processes one target's interpreted run is spread across.
///
/// Miri runs one interpreted thread at a time and reports a single CPU to the
/// program, so libtest takes a crate's tests one after another however many
/// cores the host has. A crate with hundreds of them is therefore one long
/// single-core job, and it alone sets the stage's makespan while the rest of
/// the machine idles — and a budget that fits it on a fast developer machine
/// does not fit it on a slower runner.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Spread {
    /// One process for the whole target.
    OneProcess,
    /// Enumerate the target's tests and deal them across processes, for the
    /// reason carried here: one per host core, and more wherever that would
    /// put more than [`SHARD_TESTS`] in one.
    ///
    /// The partition comes from the test binary's own `--list`, so a test
    /// added later cannot fall outside every shard and go uninterpreted while
    /// the stage still reports success.
    ///
    /// The work stays that of one process; the makespan falls to the heaviest
    /// shard. The deal is blind to cost, and where a target has fewer than
    /// [`SHARD_TESTS`] tests a core it moves with the host's core count, so
    /// expensive tests that share a shard on one host need not on another: a
    /// test is kept cheap to interpret, never left for a slower host's budget
    /// to find.
    Sharded(&'static str),
}

/// The most tests one shard holds.
///
/// Dealt one per core alone, a shard's share grows with the suite and with
/// every core the host lacks while its budget stays fixed; bounded, it holds no
/// more than this however few cores the host has, and the runner keeps every
/// core busy across the extra shards.
const SHARD_TESTS: usize = 64;

/// How many shards `tests` are dealt into on a host with `cores`.
fn shard_count(tests: usize, cores: usize) -> usize {
    cores.max(tests.div_ceil(SHARD_TESTS))
}

/// One crate the oracle is pointed at.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Target {
    /// Workspace package (`cargo miri test -p`).
    pub package: &'static str,
    /// Why this crate's safety needs an oracle.
    pub description: &'static str,
    /// Cargo features to enable, for a crate whose `unsafe` is behind one.
    /// Empty means the default build.
    pub features: &'static [&'static str],
    /// Which test targets to interpret.
    pub scope: Scope,
    /// How many processes the run is spread across.
    pub spread: Spread,
}

/// The crates whose soundness rests on a hand-written `unsafe` core.
pub const TARGETS: &[Target] = &[
    Target {
        package: "tairix-collections",
        description: "the open-addressed hash table's control array and iterators, and the \
                      shared slice's block: its layout, its elements written and dropped once, \
                      and a clone panicking part-way",
        features: &[],
        scope: Scope::LibOnly(
            "the library holds all but the crate's two integration tests, and naming it is what \
             lets its tests be dealt across cores; the integration tests are enrolled beside it",
        ),
        spread: Spread::Sharded(
            "interpreted, its tests cost fifteen minutes in one process, and a slower runner \
             overran the whole budget",
        ),
    },
    Target {
        package: "tairix-collections",
        description: "the same containers' unsafe cores driven against their models over \
                      adversarial key streams, every value dropped exactly once",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_collections",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-collections",
        description: "every heap-backed container's refusals — the indexed heap's \
                      two-table reservation, the ordered tier's splits, the range map and \
                      set — failing part-way, under a global allocator that refuses chosen \
                      requests on one thread",
        features: &[],
        scope: Scope::Test {
            name: "heap_allocation_failure",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-util",
        description: "the volatile stores a secret is wiped with, and the wiped buffer's destructor",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "mathf::tests::the_transcendentals_track_a_correctly_rounded_libm",
                "mathf::tests::angles_beside_a_quarter_turn_stay_accurate_to_the_last_bit",
                "mathf::tests::angles_past_a_million_quarter_turns_track_a_correctly_rounded_libm",
                "mathf::tests::logarithm_agrees_with_the_host_to_within_an_ulp",
            ],
            reason: "each holds the first-party transcendentals to the host's libm, within \
                     the few ulps the module promises, and the interpreter perturbs each of \
                     those host operations by a few ulps on purpose, to model how libms \
                     differ, so what they would report is its injected error rather than \
                     anything about this crate. The module they test carries no `unsafe`, and \
                     its exact operations — the square root and integer rounding — and its \
                     values held to quoted correctly rounded ones stay interpreted through the \
                     tests that remain",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-util",
        description: "`trim` under a global allocator that refuses the exact copy it asks \
                      for, the buffer it leaves as it was",
        features: &[],
        scope: Scope::Test {
            name: "trim_refusal",
            reason: "a binary of its own, outside the library's narrowed run",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-fbcon",
        description: "the hosted console's cell a pre-MMU boot writes without atomics, the \
                      scan-out slices it forms over the surface a port hands it, and the lock a \
                      fatal report busts",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "tests::a_dense_panel_draws_a_glyph_at_its_authored_size",
                "port::tests::",
            ],
            reason: "the first is safe glyph arithmetic over a 1920×1080 surface: the \
                     interpreter spends most of the crate's budget filling two million pixels \
                     that the smaller surfaces of every other test already cover. The port's \
                     tests form direct-map pointers from physical addresses, integer-to-pointer \
                     casts the interpreter refuses under strict provenance, and the module they \
                     test holds no `unsafe`",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-inline",
        description: "the allocation-free tier's inline slot arrays, and the volatile scrub a secret ring leaves behind",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-hash",
        description: "the one-shot key-publication cell the containers are keyed through",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-sync",
        description: "the MCS queue's intrusive node chain, the set-once cell's MaybeUninit, \
                      and every guard's aliasing claim",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-fuzzseed",
        description: "the metered system allocator a host test installs as its global \
                      allocator: every request handed to `System` with the caller's arguments \
                      unchanged or refused with a null pointer, a refused growth keeping the \
                      block it would have moved, and the per-thread counters it charges read \
                      without allocating",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "tests::entropy_seed_differs_across_calls",
                "tests::resolve_seed_uses_the_env_when_set",
                "tests::no_low_bit_repeats_on_a_power_of_two_period",
                "sources::tests::crate_sources_reads_what_builds_and_not_the_tests",
                "scratch::tests::a_path_already_there_is_refused_rather_than_used",
                "firmware::tests::a_named_directory_is_read_and_nothing_else",
                "firmware::tests::a_named_directory_without_the_tree_fails_rather_than_skips",
                "firmware::tests::unnamed_the_cache_is_read_where_it_is_filled",
            ],
            reason: "the first two draw an entropy seed from the realtime clock, which the \
                     isolated stage refuses to read, and the seeding carries no `unsafe`; the \
                     third is a statistic over eight thousand draws a seed, two minutes \
                     interpreted of arithmetic that reaches no `unsafe` either; the fourth \
                     writes and walks a directory and the fifth reads the realtime clock and \
                     makes one, which the isolated stage refuses, and neither the walk nor the \
                     scratch directory carries `unsafe`; three of the firmware locator's tests \
                     read and write a scratch directory, refused alike, over a rule with no \
                     `unsafe`",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-parallel",
        description: "the index-to-element erasure every parallel pass runs through: the raw \
                      element pointer `for_each` hands its jobs, the `Send`/`Sync` claims that \
                      carry it into a job closure, and the `&mut` each job reconstructs from \
                      it. Every runner in the tree — the compositor's bands, the raster \
                      passes, the client's frame — reaches undefined behaviour through this \
                      one block if the pieces are not disjoint, and the shared `Threaded` \
                      runner makes that claim under real threads where the interpreter's \
                      data-race detector can read it; and the `Published` slot's write-once \
                      storage, its one write and every read ordered by its state word, which \
                      the encoder's wavefront rows hand each other their edges through",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-gpu",
        description: "`lib/rt`'s futex lock and condition variable under the contention a \
                      device's threads put them to — work run on one thread while another \
                      parks on its fence, a context released under a waiter, a device's \
                      worker woken, parked and ended with its device, memory locked in pairs \
                      by the work and singly by the CPU — where the data-race detector reads \
                      every cell the locks guard; the crate itself forbids `unsafe`",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "device_tests::memory_the_machine_cannot_supply_is_refused_after_the_attempt",
                "pipeline::tests::constants_past_what_specialization_holds_refuse_the_module_not_its_values",
                "software::dispatch::tests::a_clear_reads_the_clock_each_check_s_work_of_it",
                "software::dispatch::tests::a_module_looping_forever_through_empty_blocks_stops_at_the_first_check_past_its_deadline",
                "software::dispatch::tests::a_huge_straight_line_block_reads_the_clock_at_each_fixed_amount_of_its_work",
                "software::dispatch::tests::a_chain_of_many_blocks_reads_the_clock_only_as_its_work_says",
                "software::dispatch::tests::a_fan_out_of_calls_runs_inlined_stops_at_its_deadline_and_is_refused_past_the_lowering_budget",
                "software::dispatch::tests::calls_of_a_function_that_makes_nothing_are_refused_past_the_lowering_budget",
                "software::dispatch::tests::a_job_of_dispatches_each_short_of_a_check_still_stops_past_its_deadline",
                "software::dispatch::tests::a_dispatch_of_no_workgroups_still_counts_the_descriptors_it_resolves",
                "software::dispatch::tests::a_dispatch_whose_last_work_is_done_is_never_stopped",
                "software::dispatch::tests::a_job_s_descriptors_are_counted_as_they_are_resolved",
                "software::dispatch::tests::pieces_run_in_turn_on_one_thread_read_the_clock_as_one_piece_would",
                "software::dispatch::tests::work_is_counted_over_the_lanes_a_tile_computes_however_few_it_keeps",
                "software::shader::lower::regs::tests::widening_past_its_steps_is_refused",
                "software::shader::tests::every_case_runs_as_expected",
                "software::shader::tests::every_case_runs_alike_guarded",
                "software::shader::tests::every_admitted_instruction_has_a_case_that_runs_it",
                "software::shader::tests::open::",
                "software::render::tests::a_pass_of_many_bins_and_flushes_draws_whole",
                "software::render::tests::a_pass_of_many_draws_binding_distinct_sets_gathers_their_memories_once",
                "software::render::tests::a_pass_of_many_draws_sharing_a_large_set_resolves_it_once",
                "software::render::indirect_tests::an_indirect_draw_s_records_are_counted_against_its_deadline",
            ],
            reason: "the first asks the host for an exbibyte so that the allocator's refusal is a \
                     real one, which the interpreter cannot represent and ends the run as \
                     resource exhaustion. The deadline and budget tests' extent is their \
                     assertion — millions of words of interpreted work to reach a clock check, a \
                     module built to the lowering bound, or two million constituents spelled out \
                     to reach the specialization budget — and, interpreted nine at once, the \
                     lowering-budget ones were unfinished after three hours, the clear across \
                     three checks 25, the specialization budget's 16, the instruction-case \
                     test 69 as it lowers and runs hundreds of modules, its guarded twin \
                     unfinished after fifty as it guards each one first, and the coverage \
                     test 8 as it admits them; the guard's answers at their edges are more \
                     of its twin, hundreds of modules each over every pair of edge values. The \
                     pass tests of many draws and flushes are their extent too — past five \
                     hundred primitives to cut a second flush, three thousand draws over sets \
                     of their own, two thousand over one set of four thousand descriptors — \
                     and the first two were unfinished after fifty minutes interpreted, the \
                     third took forty-six; the kept render tests draw the same paths, threads \
                     included, at a size the interpreter finishes. So is the indirect draw's \
                     deadline test — a quarter of a million records read to reach one look at \
                     the clock — which was unfinished after fifty minutes interpreted; the kept \
                     indirect tests read records on the same path. None \
                     carries `unsafe`, the dispatch, locks and threads they reach are the kept \
                     tests' too, every one that finished passed interpreted, and all run in full \
                     under the ordinary test matrix. Three integration tests are excluded as \
                     well: `lowering_memory` builds a program to the lowering bound, its extent \
                     its assertion, and was unfinished after thirteen minutes interpreted; \
                     `fuzz_shader`'s forty rounds of modules, each lowered and run on a serial \
                     device and one dealing its pieces in reverse on the same thread, were \
                     unfinished after ten; `served_memory` answers held waits and refuses \
                     exports on one thread with allocations refused, through the serving the \
                     library's served tests interpret. None reaches `unsafe`, a lock under \
                     contention or a thread the kept tests do not, and the metered allocator \
                     and the reversed runner are interpreted under their own crates' \
                     enrolments",
        },
        spread: Spread::Sharded(
            "interpreted, the library's tests cost over an hour in one process, most of it \
             lowering and running their modules",
        ),
    },
    Target {
        package: "tairix-gpu",
        description: "the same locks driven by the submission fuzz harness's copies, fills \
                      and updates over memories shared between buffers, its image transfers, \
                      and its passes and dispatches, direct and indirect, on a twin whose \
                      participants are threads of their own",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_gpu",
            reason: "a binary of its own, outside the library's narrowed run",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-spirv",
        description: "the shader-module decoder's every bounds check over hostile words — word \
                      framing, string scans, enumerant parameters, the definition table's \
                      binary searches — the validator's index tables, dominator walks, \
                      construct ladder and reused per-function scratch, and the encoder's \
                      packing, interpreted; the crate forbids `unsafe`, so this is the plan's \
                      standing look at the parser between an application and the GPU",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "validate::scale_tests::a_hundred_thousand_selections_in_sequence_are_admitted",
                "validate::scale_tests::nesting_to_the_bound_is_admitted_and_past_it_refused",
                "validate::scale_tests::a_call_chain_to_the_bound_is_admitted_and_past_it_refused",
                "validate::scale_tests::bindings_to_the_bound_are_admitted_and_past_it_refused",
                "validate::scale_tests::globals_to_the_bound_are_admitted_and_past_it_refused",
                "validate::scale_tests::locals_to_the_bound_are_admitted_and_past_it_refused",
                "validate::scale_tests::members_and_cases_to_the_bound_are_admitted_and_past_it_refused",
                "validate::scale_tests::samplings_to_the_bound_are_admitted_and_past_it_refused",
                "validate::scale_tests::samplings_followed_through_calls_are_admitted_within_the_work_bound_and_past_it_refused",
                "validate::cfg::ladder_tests::the_ladder_agrees_with_the_parents_on_a_chain_as_deep_as_nesting_goes",
                "validate::guard::tests::a_split_past_the_deepest_nesting_is_too_large",
                "build::tests::interning_stays_one_id_per_constant_at_a_large_module_s_scale",
            ],
            reason: "each builds modules at one of the validator's fixed bounds and one past it, \
                     a hundred thousand selections in sequence, a construct ladder as deep as \
                     nesting goes, a guard's split at the deepest nesting, or a builder holding \
                     two hundred thousand constants, so its extent is its assertion, and there \
                     it costs minutes to hours interpreted: the samplings' bound about ten \
                     minutes, the split thirty-nine, and twenty-five with the aliasing model \
                     off; the sampling work's, a million samplings followed through sixteen \
                     thousand calls, was unfinished when its shard was stopped at forty-five \
                     minutes, and the constants after fifty with or without the aliasing \
                     model. Natively each is linear in its extent: the split costs fourteen \
                     microseconds a level unoptimized at every depth from sixty-four to the \
                     bound, and a constant under two microseconds at every count from \
                     twenty-five thousand to four hundred thousand. The crate holds no \
                     `unsafe`, the tests kept take the same paths below each bound at small \
                     scale, and all twelve run in full under the ordinary test matrix; the \
                     `fuzz_spirv` harness is enrolled beside the library. The \
                     `specialize_memory` integration test is excluded too: its two tests \
                     measure what specializing holds and allocates at a size that is \
                     their assertion, a level of two million nulls and a chain of sixteen \
                     thousand operations, and the chain was unfinished after seventeen minutes \
                     interpreted; they reach no `unsafe`, the metered allocator they install is \
                     interpreted under `tairix-fuzzseed`'s own enrolment, and the library's \
                     specialization tests take the same paths at small scale",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost twenty minutes in one process, most of it assembling, \
             decoding and validating each test's modules",
        ),
    },
    Target {
        package: "tairix-spirv",
        description: "the decoder and validator held total and deterministic over mutated \
                      modules, interpreted",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_spirv",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-wgsl",
        description: "the WGSL front end's lexer, template-list discovery, bounded parser, \
                      scopes, constant evaluator, checks and emitter, and the ordered maps \
                      and fallible collections every name is interned through, interpreted; \
                      the crate forbids `unsafe`, so this is the plan's standing look at the \
                      compiler between an application's source and the validator",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "check::graph::tests::a_long_chain_orders_without_recursion",
                "parse::tests::a_long_else_if_chain_is_linked_without_recursing",
                "parse::tests::a_long_chain_of_operators_or_accesses_is_read_without_recursing",
            ],
            reason: "each builds a chain a recursive pass would overflow the stack on — a \
                     hundred thousand dependencies, twenty thousand arms, operators and \
                     indexes — so its length is its assertion. Each was unfinished after \
                     forty-five minutes interpreted, and with the aliasing model off the \
                     dependencies still took four minutes and the operators eleven. Natively \
                     the front end is linear in each chain's length. The crate holds no \
                     `unsafe`, the kept tests take the same paths over short chains, all \
                     three run in full under the ordinary test matrix, and the `run` and \
                     `fuzz_wgsl` tests are enrolled beside the library. The \
                     `compile_memory` integration test is excluded too: it compiles \
                     programs of two thousand variables, or of every pointer a function \
                     takes, at the size that is its assertion, and one of them was \
                     unfinished after twenty-five minutes interpreted; it reaches no \
                     `unsafe`, and the metered allocator it installs is interpreted under \
                     `tairix-fuzzseed`'s own enrolment",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost twenty-one minutes in one process, most of it \
             compiling and admitting each test's modules",
        ),
    },
    Target {
        package: "tairix-wgsl",
        description: "each construct compiled, admitted again and run on the software device \
                      to the value the specification gives, interpreted",
        features: &[],
        scope: Scope::Test {
            name: "run",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost fourteen minutes in one process, each lowering and \
             running the modules it compiles",
        ),
    },
    Target {
        package: "tairix-wgsl",
        description: "the front end held total and deterministic over mutated sources, and \
                      generated integer programs run to WGSL's values, interpreted",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_wgsl",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-raster",
        description: "the vector blend, blur and run-scan kernels over pixel and running-sum \
                      rows of every length against the portable reference; the lent store's \
                      one borrow of a lender, held as a raw keeper the surface moves without \
                      retagging and reclaimed on drop, over memory that holds the surface, is \
                      longer, or is refused short; bytes another process wrote scanned as \
                      pixels, over every length a vector takes; and the column bands' row spans \
                      cut from one exclusive borrow, written under a clip window and an origin \
                      from several threads at once",
        features: &[],
        scope: Scope::LibModules {
            modules: &["accel::", "lent::", "columns::"],
            reason: "the crate denies `unsafe` outside its two kernel modules, the lent-memory \
                     view and the column bands, whose own tests drive all of it, the bands' \
                     threaded one putting their disjointness before the data-race detector; \
                     the rest of the library reaches the same kernels through dispatch at \
                     image size and borrows owned surfaces as safe slices, hours interpreted \
                     for no path these do not already take",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-pcemu",
        description: "the entry into translated code: the frame copied in and out whole beside \
                      the environment its refresh helper reaches through the one pointer the \
                      code hands back, the page map's words and the helper table it is entered \
                      with, and each block's code given back exactly once",
        features: &[],
        scope: Scope::LibModules {
            modules: &["cpu::jit::native::tests::"],
            reason: "the crate denies `unsafe` outside the native executor, whose tests drive \
                     its entry and its helpers through stand-in blocks entered as generated code \
                     is; the executor's `address_tests` make code of an integer address, which \
                     the interpreter refuses under strict provenance, and the rest of the \
                     library is a machine emulated in safe code, hours interpreted for no path \
                     these do not already take",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kalloc",
        description: "the kernel heap's in-band boundary tags: the physical back-link a \
                      coalesce dereferences, the block a split carves off, the descriptor an \
                      object's page is found through, and a returned region's header",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-sync",
        description: "the same, plus the lock-diagnostics observer seam, whose function \
                      pointers and site records live only under that feature",
        features: &["lock-diagnostics"],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-sched-mlfq",
        description: "the run queue's lock-free deque, which hands a task between CPUs as a raw \
                      `Arc` pointer that exactly one party takes back",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-mem",
        description: "the slab tier's guarded storage, the remap window's slot arithmetic, the \
                      DMA pool's direct-map slices, the bounded-pointer helpers, and the direct \
                      physical map's provenance root",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "dma::tests::a_full_span_window_serves_a_multi_device_enclosure_lazily",
                "dma::tests::a_translated_carve_may_exceed_the_largest_block",
                "ramtest::tests::a_window_flushes_its_samples_a_batch_per_barrier",
                "ramtest::tests::a_stuck_cell_past_the_first_batch_is_named",
                "ramzip::tier::tests::band_cap_is_enforced_and_escalation_is_deterministic",
            ],
            reason: "the first reserves a full gigabyte of window and streams thirteen 32-page \
                     device regions through it; the second carves one page past the largest \
                     buddy block, 32 MiB. Both are zeroed on carve and volatile-cleared on \
                     release; interpreted, the per-byte aliasing bookkeeping costs four hours for \
                     the first and, at that rate, some twenty times as long for the second. Each \
                     passes when run, and what each proves beyond the rest of the module is \
                     *capacity*: the `unsafe` they reach is the same direct-map slice the other \
                     dma tests reach, and `a_translated_carve_is_served_from_scattered_blocks` \
                     drives the same multi-block mapping over a fragmented pool small enough to \
                     interpret. The two RAM-test windows are more than one batch of samples \
                     because the batching is their assertion, half a mebibyte of model cells \
                     and nearly three minutes each interpreted, through safe code the smaller \
                     windows beside them reach too. The compressed tier's cap test compresses \
                     page after page until a two-page compressed cap refuses one, the count \
                     being its assertion: eight minutes interpreted, through the compressor's \
                     safe code and the frame accesses the tier's round-trip tests reach. The \
                     crate's integration targets are excluded too: the loom model does not \
                     build under the interpreter and the fuzz harnesses are budgeted elsewhere",
        },
        spread: Spread::Sharded(
            "over five hundred tests, and interpreted they cost twenty minutes and more end to \
             end — half the pipeline's whole wall clock in one single-core process, against a \
             budget only twice that. The runner overran it",
        ),
    },
    Target {
        package: "tairix-kernel-core",
        description: "the kernel threads' control blocks a context switch reaches through raw \
                      pointers, the per-CPU resume and address-space publications, the live \
                      mapping producers, the kernel stacks and heap source, the panic \
                      backtrace's stack reader, the copies through a held shared region, and \
                      the wall clock's sequence-lock writer",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "users::tests::the_late_users_db_serves_the_installed_text",
                "users::tests::the_source_load_holds_the_exact_text_and_authenticates",
                "useradmin::tests::a_failed_persist_changes_nothing",
                "useradmin::tests::create_user_provisions_home_persists_and_binds_at_next_resolution",
                "useradmin::tests::locking_binds_at_the_next_login_and_unlock_restores",
                "useradmin::tests::modify_user_replaces_identity_fields_and_provisions_a_changed_home",
                "useradmin::tests::set_password_replaces_the_stored_record_and_rejects_malformed_ones",
                "appspawn::tests::a_bundle_walk_the_heap_cannot_hold_is_refused",
                "fs::mount::tests::a_volume_list_the_heap_cannot_hold_is_refused",
                "waitq::tests::the_wake_after_a_charged_storm_silences_the_sharers_it_wakes",
                "panic::tests::a_report_at_every_cap_keeps_to_its_share_of_the_stack",
            ],
            reason: "a login is each one's assertion, so each derives a password through PBKDF2 \
                     at the minimum accepted cost — a minute and a half a derivation \
                     interpreted, and up to four minutes a test — through the audited cipher \
                     crates and safe code; every other account test decodes precomputed \
                     records. A bundle walk and a volume list past the stable sort's 4 KiB of \
                     heap scratch are the refused walks' assertions, and each is made again \
                     for every one of its hundreds of allocations refused in turn — the \
                     walk past a shard's whole budget interpreted and the list over half of \
                     one, through safe code the smaller bundle and mount tests reach as well. \
                     A charged storm is a hundred thousand fires of a line through the \
                     interrupt table, nearly three minutes interpreted, before the safe wake \
                     path the other wake tests reach in a few. \
                     A report's stack share is the distance between its frames' \
                     locals, each of which the interpreter gives an allocation of \
                     its own at an address it picks. \
                     The library holds all but one test, and naming it is what lets \
                     them be dealt across cores; the integration test is enrolled beside it",
        },
        spread: Spread::Sharded(
            "over two thousand tests, and interpreted they cost two and a half hours in one \
             single-core process",
        ),
    },
    Target {
        package: "tairix-kernel-core",
        description: "the boot entry end to end: every phase's publications for the kernel's \
                      life, and the halt",
        features: &[],
        scope: Scope::Test {
            name: "kernel_main",
            reason: "it drives `kernel_main` whole, where the library's tests reach its phases \
                     one at a time",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel",
        description: "the trap entry's register frame read through a raw pointer and the fault \
                      paths' frame hand-off, the boot tree read from the firmware's pointer, \
                      the shared block device's cross-CPU handle, the floor's register windows \
                      and DMA slab, and the interrupt controllers' message windows",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "root_mount::",
                "program_manifests::tests::appinfo_sources_match_the_embedded_registry",
                "build_support::tests::every_target_boots_from_the_floor_its_drivers_declare",
                "build_support::bundles::tests::the_walk_finds_each_crate_holding_the_manifest",
                "user_admin_backing::tests::persist_rewrites_both_databases_on_a_volume_users_have_filled",
                "user_admin_backing::tests::provisioning_a_home_on_a_full_volume_is_refused_like_any_user_write",
                "unlock_orchestrate::tests::a_root_written_to_a_larger_medium_grows_to_fill_it",
                "writeback_service::tests::a_volume_running_down_to_its_reserve_is_recorded_both_ways",
                "volume_service::tests::attach_read_detach_lifecycle_over_a_served_fat32_volume",
            ],
            reason: "each root-mount test mounts a whole ARXFS root through the driver, and the \
                     four volume tests fill a volume or grow one to its medium block by block; \
                     interpreted, any one outlasts a shard's budget, through safe code no other \
                     test needs. The served-volume lifecycle boots the volume service once and \
                     runs every served and network scenario over it, as long again; its \
                     `unsafe` is its stand-in server's view of the shared window, a second \
                     process's mapping modelled in this one, whose kernel side `kernel/core`'s \
                     own enrolment interprets. The other three walk the source tree for its \
                     manifests, which the isolated stage refuses. The library holds every \
                     other test the crate's host build compiles, and the binary is the \
                     freestanding kernel",
        },
        spread: Spread::Sharded(
            "six hundred tests, and interpreted they cost fifty minutes in one process, more \
             than a job's whole budget",
        ),
    },
    Target {
        package: "tairix-abi",
        description: "the shared-bytes handle both shared-memory rings reach their region \
                      through, its raw-pointer copies and the atomic counters it carves out of \
                      a header, the MMIO and port-I/O accessors, and the DMA descriptor views",
        features: &[],
        scope: Scope::LibExcept {
            skip: &["switchboard_ipc::machine::tests::every_accepted_frame_is_the_encoding_of_what_it_decodes_to"],
            reason: "its two `*_ring_spsc` integration tests are enrolled beside it. The loom \
                     model does not build under the interpreter, and the fuzz harnesses read the \
                     clock for their budget, which isolation refuses. In the library, the machine \
                     report's single-byte sweep decodes and re-encodes a 2.8 KiB frame seventeen \
                     thousand times through safe code: interpreted that costs half an hour, it \
                     passes when run, and the report's round-trip tests reach the same decoder",
        },
        spread: Spread::Sharded(
            "over fifteen hundred tests, and interpreted they cost five minutes end to end in \
             one single-core process",
        ),
    },
    Target {
        package: "tairix-abi",
        description: "the frame ring's producer and consumer running at once on two threads, \
                      each through its own handle on one region: every slot copy checked for a \
                      race against the counters' release and acquire",
        features: &[],
        scope: Scope::Test {
            name: "net_ring_spsc",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-abi",
        description: "the PCM ring's producer and consumer running at once on two threads, \
                      each through its own handle on one region: every sample copy checked for \
                      a race against the positions' release and acquire",
        features: &[],
        scope: Scope::Test {
            name: "audio_ring_spsc",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-rt",
        description: "the userland global allocator's arena pointers, the thread payload's \
                      type-erased runner and its recycled rendezvous cells, and every syscall \
                      wrapper's marshalling of borrowed buffers",
        features: &[],
        scope: Scope::LibExcept {
            skip: &["tests::a_stated_size_is_read_in_whole_transfers_into_one_reservation"],
            reason: "its assertion is that a stated file is read in whole one-mebibyte \
                     transfers, so the file it reads is two of them, which the reader zeroes a \
                     byte at a time: two minutes interpreted on an idle host, through safe code \
                     the smaller read tests beside it reach as well. The library is the crate's \
                     only test target, and naming it is what lets its tests be dealt across \
                     cores",
        },
        spread: Spread::Sharded(
            "over three hundred tests, and interpreted they cost twenty minutes and more in \
             one single-core process",
        ),
    },
    Target {
        package: "tairix-vcmailbox",
        description: "the property-buffer window the owned-buffer mailbox builds over the DMA \
                      slab it holds, which must never outlive that slab",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-abi-sys",
        description: "the C-callable syscall stubs' marshalling of caller pointers into trap \
                      arguments",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-abi-trap",
        description: "the host futex's wait queues, whose waiters are nodes on their own \
                      threads' stacks, linked and unlinked through raw pointers under their \
                      bucket's lock",
        features: &["host-seam"],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drvrt",
        description: "the driver host's register windows, memory parts, DMA slabs and shared \
                      buffer, each formed over a base its syscall seam answers, and a carve's \
                      release record taken back once as its slab drops, on whichever thread",
        features: &[],
        scope: Scope::LibExcept {
            skip: &["tests::a_kernel_mapping_base_becomes_a_pointer_at_that_address"],
            reason: "it forms a pointer at an address the kernel answered, the crate's one \
                     integer-to-pointer cast, kept to the production syscall adapter, which the \
                     interpreter refuses under strict provenance; the host forms every window, \
                     slab and slice over the mock's pointers instead",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-arch-api",
        description: "the HAL's shared unsafe floor: the frame-pointer unwinder's walk over a \
                      hostile stack, the page-table reclaim walk, and the per-CPU and quiesce \
                      table publications",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-arch-aarch64",
        description: "the page-table walk's recovery of each level through its frame source, \
                      the initial-frame write into a task's kernel stack, the command \
                      queue and LPI tables the ITS and the redistributors read from memory, \
                      and a started core's lookup of its slot in the secondary-stack pool",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "gicv3::tests::a_redistributor_that_never_wakes_is_unresponsive",
                "its::tests::a_service_firmware_left_on_that_never_stops_is_refused_and_draws_nothing",
                "sidechannel::sidechannel_tests::",
                "barrier_tests::every_block_moving_the_interrupt_mask_is_a_compiler_barrier",
                "bcm2711_pm::tests::the_pinned_tree_s_v3d_names_the_line_the_block_holds",
                "platform::tests::the_pinned_tree_s_gpu_is_granted_its_bus_window",
            ],
            reason: "the first two spin a whole million-poll wait out through the model's locked \
                     register file — the redistributor wake, then the ITS quiesce — at half an \
                     hour and seven minutes interpreted; each passes when run and reaches no \
                     `unsafe`, and every other GICv3 and ITS test drives the same driver over \
                     the same model. The side-channel pins scan the port's own sources a \
                     character at a time, nine minutes interpreted, and are text searches that \
                     reach no `unsafe` at all. The barrier pin reads the port's sources from \
                     disk, which the isolated stage refuses; it is a text search reaching no \
                     `unsafe`, and its recogniser stays interpreted through its synthetic \
                     test. The crate's `real_dtb_probe` integration test and the pinned-tree tests \
                     of the PM block and the GPU's DMA window are excluded too: each reads the \
                     downloaded Pi 4 firmware blob from disk, which the interpreter refuses \
                     under isolation before the test's own absent-file skip can run; the \
                     block's model tests and the window's synthetic-tree tests stay \
                     interpreted",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost eleven minutes in one process, most of it the \
             interrupt controllers' models walking their register files and the tables they \
             read from memory",
        ),
    },
    Target {
        package: "tairix-arch-riscv64",
        description: "the same walk and initial-frame write for Sv39, plus the direct physical \
                      map's gigapage leaves",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "trap::sum_tests::no_write_in_the_port_sets_sum",
                "flags_tests::no_block_claiming_to_preserve_the_flags_writes_them",
                "barrier_tests::every_block_moving_the_interrupt_mask_is_a_compiler_barrier",
            ],
            reason: "the first walks and reads the S-mode sources of the port and the kernel \
                     binary, and the other two the port's own, which the isolated stage \
                     refuses; they are text searches reaching no `unsafe`, and the checks they \
                     apply stay interpreted through their synthetic tests",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-arch-x86_64",
        description: "the same walk and initial-frame write for 4-level paging, whose pool and \
                      reclaim verticals run over the real page-table allocator",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "xstate::tests::every_return_to_ring_3_holds_the_tasks_own_state",
                "xstate::tests::a_resume_that_ignores_where_the_area_last_lived_is_caught",
                "sidechannel::sidechannel_tests::",
                "interrupts::stub_align_tests::",
                "barrier_tests::every_block_moving_the_interrupt_mask_is_a_compiler_barrier",
            ],
            reason: "the two sweeps are safe-logic models of the FP-state resume rule, each \
                     interpreting hundreds of thousands of allocating steps; the port's \
                     `unsafe` there is target-only asm the host run never compiles, the \
                     layout, init-image and state-machine tests beside them stay enrolled, \
                     and both sweeps run in full under the ordinary test matrix. The \
                     side-channel pins and the entry-stub simulations read the port's own \
                     sources a character at a time, twelve minutes interpreted between them, \
                     and are text searches that reach no `unsafe` at all. The barrier pin \
                     reads the port's sources from disk, which the isolated stage refuses; it \
                     is a text search reaching no `unsafe`, and its recogniser stays \
                     interpreted through its synthetic test. The `fuzz_acpi` \
                     harness beside the lib drives only the safe firmware-table parsers, which \
                     the fuzz stage runs",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost thirteen minutes in one process and over twenty on a \
             slower runner",
        ),
    },
    Target {
        package: "tairix-arch-wasm32",
        description: "the syscall entry's call through the published dispatch callback with the \
                      argument block it lends",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-fdt",
        description: "a device tree taken from the bare address the firmware hands over: its \
                      header read in place before the length it declares is trusted, then the \
                      whole blob",
        features: &[],
        scope: Scope::LibOnly(
            "the library's tests drive `from_ptr`, the crate's one `unsafe`; the `fuzz_fdt` \
             harness beside them drives only the safe parser, over a hundred thousand random \
             trees, which the fuzz stage runs",
        ),
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-iommu-api",
        description: "the I/O page-table engine's volatile entry reads and writes through the \
                      pointers its frame source hands out, and the host frame arena's boxed \
                      tables every family's model is walked over",
        features: &[],
        scope: Scope::LibOnly(
            "the library is the crate's only test target; naming it is what lets its tests be \
             dealt across cores",
        ),
        spread: Spread::Sharded(
            "interpreted, its tests cost nine minutes in one process, most of it the reference \
             model's conformance suites and the domain tests' windows",
        ),
    },
    Target {
        package: "tairix-kernel-iommu-vtd",
        description: "the root and context table entries the VT-d family reads and writes \
                      through its frame source's pointers",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-iommu-smmuv3",
        description: "the stream table, context descriptors and both queues the SMMUv3 family \
                      reads and writes through its frame source's pointers",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-iommu-riscv",
        description: "the device directory, its contexts and both queues the RISC-V IOMMU \
                      family reads and writes through its frame source's pointers, and the \
                      sixteen-kilobyte second-stage roots the engine walks as blocks",
        features: &[],
        scope: Scope::LibOnly(
            "the library is the crate's only test target; naming it is what lets its tests be \
             dealt across cores",
        ),
        spread: Spread::Sharded(
            "interpreted, its tests cost two minutes in one process, most of it the fault \
             queue's overflow and the two conformance suites",
        ),
    },
    Target {
        package: "tairix-kernel-iommu-v3d",
        description: "the flat tables of 32-bit entries the V3D family reads and writes \
                      through its frame source's pointers",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-iommu-amdvi",
        description: "the device table, interrupt remapping tables and both rings the AMD-Vi \
                      family reads and writes through its frame source's pointers",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "tests::a_bridge_s_table_is_forgotten_at_once_where_the_unit_can",
                "tests::an_entry_the_unit_cannot_confirm_is_never_handed_out",
                "tests::an_io_apic_pin_raises_its_entry_by_index",
                "tests::a_remapping_unit_passes_the_interrupt_suite",
                "tests::a_source_remapped_after_the_switch_is_pointed_at_once",
                "tests::a_unit_flushing_every_device_passes_the_interrupt_suite",
                "tests::a_unit_running_commands_only_once_translating_passes",
                "tests::a_unit_that_cannot_flush_at_once_flushes_every_device_and_passes",
                "tests::extended_entries_deliver_32_bit_destinations",
                "tests::a_device_s_table_pointer_is_written_again_until_its_flush_is_confirmed",
                "tests::a_map_is_flushed_only_on_a_unit_that_may_cache_absent_entries",
            ],
            reason: "each but the last switches interrupt remapping, which rewrites every one of \
                     the 65,536 device table entries and, on a unit without INVALIDATE_ALL, \
                     flushes each device; the last brings four units up, one per capability \
                     header, whose fields safe code reads. Six to twelve minutes a test \
                     interpreted, and a slower runner spent two thirds of its job budget on one. \
                     The family carries no `unsafe` of its own, every entry they write goes \
                     through the frame memory accessors the kept tests interpret, and all eleven \
                     run in full under the ordinary test matrix",
        },
        spread: Spread::Sharded(
            "interpreted, the kept tests take tens of minutes in one process, each bringing a \
             unit up over its 65,536-entry device table",
        ),
    },
    Target {
        package: "tairix-kernel-iommu-virtio",
        description: "the request, probe and report buffers and both rings the virtio-iommu \
                      family builds as ring slabs over its frame source's blocks, and the \
                      domain shadows the engine walks",
        features: &[],
        scope: Scope::LibOnly(
            "the library is the crate's only test target; naming it is what lets its tests be \
             dealt across cores",
        ),
        spread: Spread::Sharded(
            "interpreted, its tests cost four and a half minutes in one process, most of it \
             the two conformance suites and the report queue's repeated rounds",
        ),
    },
    Target {
        package: "tairix-virtio",
        description: "the split and packed rings' device-side views, which the mock device \
                      reaches by device address through each DMA slab's own pointer, and the \
                      bounce buffers' scrub of what a device held",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-kernel-virtio",
        description: "the in-kernel DMA host's slabs, whose free re-enters the host through \
                      the pointer each carries and finds its buffer by slot, and the register \
                      windows the provisioning walks map over storage their mapper owns",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-storage-virtio-blk",
        description: "`lib/virtio`'s rings and slabs along a block driver's own paths: staging \
                      a sensitive payload, abandoning a chain the device still holds, and \
                      scrubbing what it gives back",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-accelerator-virtio-crypto",
        description: "`lib/virtio`'s rings and slabs along a crypto driver's own paths: a key \
                      the device reads, a session it may still hold, and the key's scrub once \
                      it comes back",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-virtio-net",
        description: "`lib/virtio`'s rings and slabs along a network driver's own paths: the \
                      receive pool the device fills, the transmit chains it reads, and the \
                      control queue a refused command resets",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-virtio-input",
        description: "`lib/virtio`'s rings and slabs along an input driver's own paths: the \
                      event buffers posted before the device is armed, and the status queue",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-audio-virtio-snd",
        description: "`lib/virtio`'s rings and slabs along a sound driver's own paths: the \
                      periods lent to the device and freed only once it hands them back, and \
                      the control and event queues",
        features: &[],
        scope: Scope::AllTargets,
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-display-gpu-virtio",
        description: "`lib/virtio`'s rings and slabs along a display driver's own paths: the \
                      batch a present submits whole, a backing the device may still read, and \
                      the pointer image the cursor queue transfers; and the windows a Venus \
                      context's host blobs are mapped through, written and read as its \
                      exchanges and jobs travel",
        features: &[],
        scope: Scope::LibExcept {
            skip: &[
                "venus::backend::tests::render_tests::records_outrunning_their_slot_split_their_pass_into_rendering_instances",
            ],
            reason: "the library holds all but the crate's two fuzz harnesses, enrolled beside \
                     it, and naming it is what lets its tests be dealt across cores. The test \
                     skipped is its own extent: a pass splits only once it checks more records \
                     than a slot holds, each read by the pinned check the test's renderer runs \
                     on the software device's interpreter, and interpreted it took twenty-seven \
                     minutes. It carries no `unsafe`, the job streams, blobs and checks it \
                     reaches are the kept tests' too, and it runs in full under the ordinary \
                     test matrix",
        },
        spread: Spread::Sharded(
            "interpreted, its tests cost tens of minutes in one process, each Venus test \
             bringing a host up on a thread beside the driver's",
        ),
    },
    Target {
        package: "tairix-drv-display-gpu-virtio",
        description: "the answers a hostile device writes, decoded fail-closed",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_gpu_answers",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-display-gpu-virtio",
        description: "the Venus replies a hostile renderer writes, read fail-closed and \
                      narrowed into the inline arrays of the statement the seam takes",
        features: &[],
        scope: Scope::Test {
            name: "fuzz_venus_replies",
            reason: "a binary of its own, so it cannot share the sharded library's listing",
        },
        spread: Spread::OneProcess,
    },
    Target {
        package: "tairix-drv-network-genet",
        description: "the frame carve the descriptor engines master, its release only once \
                      both engines stopped, and the shared frame rings' atomic headers",
        features: &[],
        scope: Scope::LibOnly(
            "the library holds every test; naming it is what lets its tests be dealt across \
             cores",
        ),
        spread: Spread::Sharded(
            "interpreted, its tests cost six minutes in one process, each bringing a device up \
             over a frame carve of half a mebibyte",
        ),
    },
];

/// Miri's own flags.
///
/// Stacked Borrows is the stricter aliasing model of the two Miri ships and is
/// the one an intrusive, pointer-based container is most likely to violate, so
/// the default stands. Isolation stays on — a container touches no clock, no
/// filesystem, and no network, and a stage that needed to would be telling us
/// something — with the one harness seed forwarded so a reported failure
/// replays exactly.
const MIRIFLAGS: &str = "-Zmiri-strict-provenance";

/// The flags every interpreted build adds to the caller's: `sha2`'s portable
/// backend for SHA-256 and SHA-512 alike, so every host interprets one SHA-2.
/// No interpreter on an AArch64 host executes the SHA-2 instructions `sha2`'s
/// hardware backends issue, and both read their round constants through
/// one-element borrows, which Stacked Borrows refuses (`plans/OPEN-DEFECTS.md`
/// D1588). The key is the family-wide one: `sha2` 0.11 takes SHA-512's backend
/// from no key of its own.
const SHA2_PORTABLE: [&str; 2] = ["--cfg", "sha2_backend=\"soft\""];

/// Tests whose code reaches an operation the interpreter cannot execute on a
/// host of one architecture: a run there skips them, and a run on any other
/// host interprets them. What is skipped reports no undefined behaviour; it
/// is refused, as an operation the isolated stage refuses is.
struct HostRefusal {
    /// The enrolled package whose library holds them.
    package: &'static str,
    /// The host architecture, as [`std::env::consts::ARCH`] names it.
    arch: &'static str,
    /// libtest `--skip` patterns.
    skip: &'static [&'static str],
    /// What the interpreter refuses there.
    reason: &'static str,
}

const HOST_REFUSALS: &[HostRefusal] = &[HostRefusal {
    package: "tairix-raster",
    arch: "aarch64",
    skip: &[
        "accel::tests::every_blur_candidate",
        "accel::tests::the_blur_candidate_is_chosen",
        "accel::tests::every_candidate_this_host_runs",
    ],
    reason: "the NEON blur's rounded mean shifts each lane by a count held in a register \
             (`vshlq_u64`), which the interpreter cannot execute; the NEON blend and scan \
             kernels are interpreted, and the matrix runs the NEON blur against the portable \
             one natively",
}];

/// The refusals that bind `target` on a host of `arch`.
fn refusals_on<'a>(
    target: &'a Target,
    arch: &'a str,
) -> impl Iterator<Item = &'static HostRefusal> + 'a {
    HOST_REFUSALS
        .iter()
        .filter(move |refusal| refusal.package == target.package && refusal.arch == arch)
}

/// The libtest `--skip` patterns `target` runs under on a host of `arch`: its
/// scope's exclusions, then what the interpreter refuses there.
fn skips(target: &Target, arch: &str) -> Vec<&'static str> {
    let mut skips = target.scope.skip_patterns().to_vec();
    skips.extend(refusals_on(target, arch).flat_map(|refusal| refusal.skip.iter().copied()));
    skips
}

/// Whether a run of `target` in one process on a host of `arch` names the
/// tests it runs or skips, so it lists its binary first to check each name.
fn lists_first(target: &Target, arch: &str) -> bool {
    target.scope.lists_first() || refusals_on(target, arch).next().is_some()
}

/// What the test binary of `target` is handed on a host of `arch`: its scope's
/// filter, then [`skips`].
fn harness_args(target: &Target, arch: &str) -> Vec<&'static str> {
    let mut args = target.scope.filters().to_vec();
    for pattern in skips(target, arch) {
        args.extend(["--skip", pattern]);
    }
    args
}

/// Parsed `miri` arguments.
pub struct Options {
    /// The packages the run is restricted to.
    packages: Filter,
    /// Base seed for the harnesses, so a reported failure replays.
    seed: Option<u64>,
    /// List the targets and exit.
    list: bool,
}

/// Parse `--package <name>`, once for each package, `--seed <n>`, and `--list`.
pub fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut opts = Options {
        packages: Filter::default(),
        seed: None,
        list: false,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str() {
            Some("--list") => opts.list = true,
            Some("--package" | "-p") => opts.packages.take("miri", "--package", &mut rest)?,
            Some("--seed") => {
                let value = rest
                    .next()
                    .and_then(|v| v.to_str())
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or_else(|| "miri: --seed needs a u64".to_string())?;
                opts.seed = Some(value);
            }
            _ => {
                return Err(format!(
                    "miri: unexpected argument {}; usage: cargo xtask miri \
                     [--package <name>]... [--seed <n>] [--list]",
                    arg.display()
                ))
            }
        }
    }
    Ok(opts)
}

/// The targets a run covers, honouring `--package`: every one of a package
/// named, as a crate whose `unsafe` is split across features has one for each
/// build.
fn selected(opts: &Options) -> Result<Vec<&'static Target>, String> {
    opts.packages
        .named("miri", "--package", TARGETS, |t| t.package)
}

/// Run the oracle over every selected crate, failing closed.
pub fn run(ctx: &Context, args: &[OsString]) -> Result<(), String> {
    let opts = parse(args)?;
    if opts.list {
        for target in TARGETS {
            outln!("{:<24} {}", target.package, target.description)?;
        }
        return Ok(());
    }
    crate::commands::cargo_subcommand_available(ctx, "miri").map_err(|why| {
        format!(
            "{why}; install miri with `rustup component add miri` (it is pinned in \
             rust-toolchain.toml, so `rustup toolchain install` also brings it)"
        )
    })?;

    let targets = selected(&opts)?;
    for target in &targets {
        for refusal in refusals_on(target, std::env::consts::ARCH) {
            noteln!(
                "xtask: [{}] skips {} on this {} host: {}",
                scope_label(target),
                refusal.skip.join(", "),
                refusal.arch,
                refusal.reason
            );
        }
    }
    // Each package is an independent host process, so the set runs
    // concurrently under the shared bounded runner rather than paying the sum
    // of the interpreter's costs.
    //
    // Whole runs are emitted first. Every job weighs one unit, so the runner
    // admits them in the order given; a shard is a bounded slice of a crate
    // where a whole run is not, so started while the runner is still empty the
    // longest runs' tails land inside the stage rather than after everything
    // else has drained.
    let mut jobs: Vec<Job> = Vec::new();
    let mut shards: Vec<Job> = Vec::new();
    for (index, &target) in targets.iter().enumerate() {
        let seed = seed::job_seed(opts.seed, index);
        match target.spread {
            Spread::Sharded(_) => match shard_jobs(ctx, target, seed) {
                Ok(dealt) => shards.extend(dealt),
                // Carried into the runner as a failing job rather than
                // returned from here, so a crate whose listing cannot be read
                // does not hide every other crate's result.
                Err(why) => {
                    jobs.push(Job::closure(scope_label(target), 1, move || Err(why)));
                }
            },
            // A run in one process lists nothing to deal, so one whose scope
            // names tests lists them as it starts, to check each name.
            Spread::OneProcess if lists_first(target, std::env::consts::ARCH) => {
                let listing = listing_command(ctx, target, seed);
                let children = std::sync::Arc::clone(&ctx.children);
                let check = move || run_listing(&children, target, listing).map(drop);
                jobs.push(whole_job(ctx, target, seed).checked_by(check));
            }
            Spread::OneProcess => jobs.push(whole_job(ctx, target, seed)),
        }
    }
    jobs.append(&mut shards);
    let concurrency = parallel::default_concurrency(jobs.len());
    parallel::run(&ctx.children, jobs, concurrency)
}

/// The `cargo miri test` invocation for `target`, without the libtest
/// arguments that decide *which* of its tests run.
fn base_command(ctx: &Context, target: &Target, seed: u64) -> Command {
    let mut cmd: Command = ctx.cargo();
    cmd.args(["miri", "test", "-p", target.package, "--locked"]);
    match target.scope {
        Scope::AllTargets => {}
        Scope::LibOnly(_) | Scope::LibExcept { .. } | Scope::LibModules { .. } => {
            cmd.arg("--lib");
        }
        Scope::Test { name, .. } => {
            cmd.args(["--test", name]);
        }
    }
    if !target.features.is_empty() {
        cmd.args(["--features", &target.features.join(",")]);
    }
    cmd.env(seed::FUZZ_SEED_ENV, seed.to_string());
    // Miri hides the host environment from the interpreted program, so the
    // seed is forwarded explicitly; without it the harness falls back to the
    // wall clock, which isolation correctly refuses.
    cmd.env(
        "MIRIFLAGS",
        format!("{MIRIFLAGS} -Zmiri-env-forward={}", seed::FUZZ_SEED_ENV),
    );
    crate::rustflags::add(&mut cmd, &SHA2_PORTABLE);
    cmd
}

/// How a label names the target's scope.
fn scope_label(target: &Target) -> String {
    let scope = match target.scope {
        Scope::AllTargets => String::new(),
        Scope::LibOnly(_) => " --lib".to_string(),
        Scope::LibExcept { .. } => " --lib (part)".to_string(),
        Scope::LibModules { modules, .. } => format!(" --lib {}", modules.join(" ")),
        Scope::Test { name, .. } => format!(" --test {name}"),
    };
    if target.features.is_empty() {
        format!("miri {}{scope}", target.package)
    } else {
        format!(
            "miri {}{scope} +{}",
            target.package,
            target.features.join(",")
        )
    }
}

/// One package's whole interpreted test run, in a single process.
fn whole_job(ctx: &Context, target: &Target, seed: u64) -> Job {
    let mut cmd = base_command(ctx, target, seed);
    let harness = harness_args(target, std::env::consts::ARCH);
    let account = if harness.is_empty() {
        Account::Everything
    } else {
        cmd.arg("--").args(harness);
        Account::Selected
    };
    Job::new(format!("{} (seed {seed})", scope_label(target)), cmd).accounted(account)
}

/// One job per shard of `target`'s tests.
///
/// Every shard of a target carries the *same* seed: the shard count can come
/// from the host, so a per-shard seed would make a reported failure replay
/// only on a machine with the same core count.
fn shard_jobs(ctx: &Context, target: &Target, seed: u64) -> Result<Vec<Job>, String> {
    // Listing builds the target, so the shards behind it are cargo no-ops
    // that go straight to interpreting.
    let names = run_listing(&ctx.children, target, listing_command(ctx, target, seed))?;
    let found = names.len();
    let shards = deal(names, shard_count(found, parallel::host_parallelism()));
    noteln!(
        "xtask: [{}] {found} tests dealt across {} processes",
        scope_label(target),
        shards.len()
    );
    let total = shards.len();
    Ok(shards
        .into_iter()
        .enumerate()
        .map(|(index, names)| shard_job(ctx, target, seed, (index + 1, total), &names))
        .collect())
}

/// The job interpreting shard `nth` of `target`'s tests, `names`, held to
/// passing exactly those: its summary counts every other shard's as filtered.
fn shard_job(
    ctx: &Context,
    target: &Target,
    seed: u64,
    (nth, total): (usize, usize),
    names: &[String],
) -> Job {
    let mut cmd = base_command(ctx, target, seed);
    cmd.arg("--").arg("--exact").args(names);
    Job::new(
        format!("{} shard {nth}/{total} (seed {seed})", scope_label(target)),
        cmd,
    )
    .accounted(Account::Exactly(names.len() as u64))
}

/// The command listing every test of `target`'s binary, so its scope's
/// filters and skips can each be checked against the names.
fn listing_command(ctx: &Context, target: &Target, seed: u64) -> Command {
    let mut cmd = base_command(ctx, target, seed);
    cmd.arg("--").arg("--list");
    cmd
}

/// The tests `listing` reports that `target`'s scope runs: within one of its
/// filters and outside its skips. A filter or skip naming no listed test is
/// refused — a module or test renamed since would leave the oracle or run
/// under it unseen, and a deleted one leaves the entry dead — and so are
/// skips that leave nothing to run, which would report success having
/// interpreted none.
fn run_listing(
    children: &Children,
    target: &Target,
    listing: Command,
) -> Result<Vec<String>, String> {
    let label = format!("{} --list", scope_label(target));
    let listed = capture(children, &label, listing)?;
    let names = parse_listing(&listed).map_err(|why| format!("{label}: {why}"))?;
    within(names, target.scope.filters())
        .and_then(|names| unskipped(names, &skips(target, std::env::consts::ARCH)))
        .map_err(|why| format!("{label}: {why}"))
}

/// The `names` within one of `filters`, all of them where there are none,
/// refusing a filter within no name.
fn within(names: Vec<String>, filters: &[&str]) -> Result<Vec<String>, String> {
    if filters.is_empty() {
        return Ok(names);
    }
    if let Some(stale) = stale_pattern(&names, filters) {
        return Err(format!(
            "the filter `{stale}` matches no test; a module renamed since would \
             leave the stage without interpreting it, and with no failure"
        ));
    }
    Ok(names
        .into_iter()
        .filter(|name| filters.iter().any(|filter| name.contains(filter)))
        .collect())
}

/// The `names` none of `skips` drops, refusing a skip within no name and
/// skips that drop every one.
fn unskipped(names: Vec<String>, skips: &[&str]) -> Result<Vec<String>, String> {
    if let Some(stale) = stale_pattern(&names, skips) {
        return Err(format!(
            "the skip `{stale}` matches no test; a test renamed since would run \
             interpreted unskipped, and a deleted one leaves the entry dead"
        ));
    }
    let kept: Vec<String> = names
        .into_iter()
        .filter(|name| !skipped(name, skips))
        .collect();
    if kept.is_empty() {
        return Err("every test is skipped, so the stage would interpret nothing".to_string());
    }
    Ok(kept)
}

/// Whether libtest's `--skip` drops `name` for one of `skips`: a pattern
/// within it.
fn skipped(name: &str, skips: &[&str]) -> bool {
    skips.iter().any(|pattern| name.contains(pattern))
}

/// The first of `patterns` within none of `names`, as libtest matches a
/// filter or a skip.
fn stale_pattern<'p>(names: &[String], patterns: &[&'p str]) -> Option<&'p str> {
    patterns
        .iter()
        .copied()
        .find(|pattern| !names.iter().any(|name| name.contains(pattern)))
}

/// The test names in a libtest `--list` listing, checked against the count
/// libtest declares at the end of it.
///
/// The cross-check is what makes the partition trustworthy: without it a
/// change to the listing format would shrink the set of names silently, and
/// the stage would interpret a subset and still report success.
fn parse_listing(listing: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = listing
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_string)
        .collect();
    let declared = declared_count(listing).ok_or_else(|| {
        "the listing declares no test count, so the names read out of it \
         cannot be checked"
            .to_string()
    })?;
    if declared != names.len() {
        return Err(format!(
            "the listing declares {declared} tests but {} names were read \
             out of it",
            names.len()
        ));
    }
    if names.is_empty() {
        return Err("no tests to interpret; a target with nothing to run \
                    would report success having interpreted nothing"
            .to_string());
    }
    Ok(names)
}

/// The count from libtest's closing `N tests, M benchmarks` line.
fn declared_count(listing: &str) -> Option<usize> {
    listing.lines().rev().find_map(|line| {
        let (count, rest) = line.split_once(' ')?;
        (rest.starts_with("test") && rest.contains("benchmark"))
            .then(|| count.parse().ok())
            .flatten()
    })
}

/// Deal `names` round-robin into at most `ways` shards.
///
/// Round-robin rather than contiguous blocks: the listing is sorted by test
/// path, so consecutive names are the ones most likely to cost alike, and
/// dealing them spreads an expensive module across every shard instead of
/// stacking it into one.
fn deal(names: Vec<String>, ways: usize) -> Vec<Vec<String>> {
    if names.is_empty() {
        return Vec::new();
    }
    let ways = ways.clamp(1, names.len());
    let mut shards = vec![Vec::new(); ways];
    for (position, name) in names.into_iter().enumerate() {
        shards[position % ways].push(name);
    }
    shards
}

/// Run `cmd` to completion under the standard command budget and return its
/// stdout, failing closed.
fn capture(children: &Children, label: &str, mut cmd: Command) -> Result<String, String> {
    let output = output_or_reason(children, label, &mut cmd, children.ordinary_budget())?;
    String::from_utf8(output.stdout)
        .map_err(|err| format!("{label} produced output that is not UTF-8: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{
        base_command, deal, harness_args, lists_first, parse, parse_listing, selected, shard_count,
        shard_job, skipped, skips, stale_pattern, unskipped, whole_job, within, Scope, Spread,
        HOST_REFUSALS, SHARD_TESTS, TARGETS,
    };
    use crate::children::Children;
    use crate::commands::libtest::Account;
    use crate::rustflags::tests::flags_of;
    use crate::Context;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A whole run is held to every test, or every test its skips leave, and
    /// a shard to exactly the tests it was dealt.
    #[test]
    fn every_miri_job_is_held_to_its_account() {
        let ctx = Context {
            workspace_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            cargo: OsString::from("true"),
            children: Arc::new(Children::new(None)),
        };
        for target in TARGETS {
            let account = if harness_args(target, std::env::consts::ARCH).is_empty() {
                Account::Everything
            } else {
                Account::Selected
            };
            assert_eq!(
                whole_job(&ctx, target, 1).account(),
                Some(account),
                "{}",
                target.package
            );
            let names = ["a::one".to_string(), "a::two".to_string()];
            assert_eq!(
                shard_job(&ctx, target, 1, (1, 4), &names).account(),
                Some(Account::Exactly(2))
            );
        }
    }

    /// Every interpreted build takes `sha2`'s portable backend after the
    /// caller's flags, as cargo reads them, whatever the caller set.
    #[test]
    fn an_interpreted_build_carries_the_portable_sha2_after_the_caller_s_flags() {
        let ctx = Context {
            workspace_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            cargo: OsString::from("true"),
            children: Arc::new(Children::new(None)),
        };
        for target in TARGETS {
            let (encoded, removes_plain) = flags_of(&base_command(&ctx, target, 1));
            assert!(
                encoded.is_some_and(|flags| flags.ends_with("--cfg\u{1f}sha2_backend=\"soft\"")),
                "{}",
                target.package
            );
            assert!(removes_plain, "{}", target.package);
        }
    }

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_listing_keeps_what_its_skips_leave_and_refuses_skips_that_leave_none() {
        let names = || {
            vec![
                "mathf::tests::host".to_string(),
                "mathf::tests::near_zero".to_string(),
            ]
        };
        assert_eq!(
            unskipped(names(), &["host"]),
            Ok(vec!["mathf::tests::near_zero".to_string()])
        );
        let stale = unskipped(names(), &["renamed"]).expect_err("stale");
        assert!(stale.contains("`renamed` matches no test"), "{stale}");
        let none = unskipped(names(), &["tests::"]).expect_err("nothing left");
        assert!(none.contains("every test is skipped"), "{none}");
    }

    #[test]
    fn a_skip_naming_no_listed_test_is_found_stale() {
        let names = vec![
            "dispatch::tests::a_job_s_descriptors_are_counted".to_string(),
            "dispatch::tests::two_sets".to_string(),
        ];
        assert_eq!(stale_pattern(&names, &["dispatch::tests::two_sets"]), None);
        assert_eq!(
            stale_pattern(
                &names,
                &["a_job_s", "dispatch::tests::a_dispatch_s_descriptors"]
            ),
            Some("dispatch::tests::a_dispatch_s_descriptors"),
            "a renamed test's old name"
        );
        assert!(
            skipped(&names[0], &["a_job_s"]),
            "a part of the name, as libtest matches"
        );
        assert!(!skipped(&names[1], &["a_job_s"]));
    }

    #[test]
    fn a_listing_keeps_what_its_filters_name_and_refuses_a_filter_naming_none() {
        let names = || {
            vec![
                "accel::tests::blend".to_string(),
                "lent::tests::borrow".to_string(),
                "scan::tests::rows".to_string(),
            ]
        };
        assert_eq!(within(names(), &[]), Ok(names()), "no filter keeps all");
        assert_eq!(
            within(names(), &["accel::", "lent::"]),
            Ok(vec![
                "accel::tests::blend".to_string(),
                "lent::tests::borrow".to_string(),
            ])
        );
        let stale = within(names(), &["accel::", "lend::"]).expect_err("a renamed module");
        assert!(stale.contains("`lend::` matches no test"), "{stale}");
    }

    /// A filter narrows a run by name as much as a skip does, so either has
    /// a one-process run list its binary first.
    #[test]
    fn a_scope_naming_tests_to_run_or_skip_is_listed_first() {
        let reason = "";
        assert!(Scope::LibModules {
            modules: &["lent::"],
            reason
        }
        .lists_first());
        assert!(Scope::LibExcept {
            skip: &["host"],
            reason
        }
        .lists_first());
        for whole in [
            Scope::AllTargets,
            Scope::LibOnly(reason),
            Scope::Test {
                name: "fuzz",
                reason,
            },
        ] {
            assert!(!whole.lists_first(), "{whole:?}");
        }
    }

    #[test]
    fn no_arguments_selects_every_target() {
        let opts = parse(&[]).expect("no arguments");
        assert_eq!(selected(&opts).expect("all").len(), TARGETS.len());
    }

    /// Regression: a second name replaced the first, so a run of both
    /// interpreted one and passed.
    #[test]
    fn each_package_named_adds_to_the_run() {
        let asked = ["--package", "tairix-hash", "-p", "tairix-fdt"];
        let opts = parse(&args(&asked)).expect("filter");
        let mut run: Vec<_> = selected(&opts)
            .expect("known packages")
            .iter()
            .map(|t| t.package)
            .collect();
        run.sort_unstable();
        assert_eq!(run, ["tairix-fdt", "tairix-hash"]);
        let one_unknown = parse(&args(&["-p", "tairix-hash", "-p", "nope"])).expect("filter");
        assert!(selected(&one_unknown).is_err());
    }

    #[test]
    fn a_package_filter_selects_exactly_one_target() {
        let opts = parse(&args(&["--package", "tairix-hash"])).expect("filter");
        let chosen = selected(&opts).expect("one");
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].package, "tairix-hash");
    }

    /// A crate whose library is sharded has one target per test binary, and a
    /// filter that returned only the library would leave its integration
    /// tests uninterpreted while reporting success.
    #[test]
    fn a_package_filter_selects_every_test_binary_of_that_package() {
        let opts = parse(&args(&["--package", "tairix-collections"])).expect("filter");
        let mut binaries: Vec<_> = selected(&opts)
            .expect("every binary")
            .iter()
            .map(|t| t.scope.binary())
            .collect();
        binaries.sort_unstable();
        assert_eq!(
            binaries,
            [
                Some("fuzz_collections"),
                Some("heap_allocation_failure"),
                Some("lib")
            ]
        );
    }

    /// A crate whose `unsafe` is split across features has one target per
    /// build, and a filter that returned only the first would run one and
    /// report success for both.
    #[test]
    fn a_package_filter_selects_every_feature_build_of_that_package() {
        let opts = parse(&args(&["--package", "tairix-sync"])).expect("filter");
        let chosen = selected(&opts).expect("both builds");
        assert_eq!(
            chosen.len(),
            TARGETS
                .iter()
                .filter(|t| t.package == "tairix-sync")
                .count()
        );
        assert!(chosen.iter().any(|t| t.features.is_empty()));
        assert!(chosen
            .iter()
            .any(|t| t.features.contains(&"lock-diagnostics")));
    }

    #[test]
    fn an_unknown_package_is_refused_rather_than_silently_skipped() {
        let opts = parse(&args(&["--package", "nope"])).expect("filter");
        assert!(selected(&opts).is_err());
    }

    #[test]
    fn a_malformed_argument_is_refused() {
        assert!(parse(&args(&["--seed"])).is_err());
        assert!(parse(&args(&["--seed", "not-a-number"])).is_err());
        assert!(parse(&args(&["--what"])).is_err());
    }

    /// A host's refusal names an enrolled package, says why, and is skipped
    /// on that host alone.
    #[test]
    fn a_host_refusal_is_skipped_on_its_host_alone() {
        for refusal in HOST_REFUSALS {
            let target = TARGETS
                .iter()
                .find(|target| target.package == refusal.package)
                .unwrap_or_else(|| panic!("{} is not enrolled", refusal.package));
            assert!(!refusal.reason.trim().is_empty(), "{}", refusal.package);
            assert!(!refusal.skip.is_empty(), "{}", refusal.package);
            let there = harness_args(target, refusal.arch);
            for pattern in refusal.skip {
                assert!(
                    there.windows(2).any(|pair| pair == ["--skip", *pattern]),
                    "{pattern} is skipped on {}",
                    refusal.arch
                );
            }
            assert!(
                lists_first(target, refusal.arch),
                "a run on {} checks its refused names still match",
                refusal.arch
            );
            assert_eq!(
                skips(target, "a host of another architecture"),
                target.scope.skip_patterns(),
                "{}",
                refusal.package
            );
        }
    }

    /// A narrowed scope must say why, so a future reader can tell a
    /// considered exclusion from one added to make a run go green.
    #[test]
    fn a_narrowed_scope_carries_its_reason() {
        for target in TARGETS {
            let reason = match target.scope {
                Scope::AllTargets => None,
                Scope::LibOnly(reason)
                | Scope::LibExcept { reason, .. }
                | Scope::LibModules { reason, .. }
                | Scope::Test { reason, .. } => Some(reason),
            };
            if let Some(reason) = reason {
                assert!(
                    !reason.trim().is_empty(),
                    "{} is narrowed with no reason",
                    target.package
                );
            }
            if let Scope::LibExcept { skip, .. } = target.scope {
                assert!(
                    !skip.is_empty(),
                    "{} excludes nothing, so it is not a narrowed scope",
                    target.package
                );
                for pattern in skip {
                    assert!(
                        !pattern.trim().is_empty(),
                        "{} carries an empty skip pattern",
                        target.package
                    );
                }
            }
        }
    }

    /// A sharded target must say why, for the same reason a narrowed scope
    /// must: a reader has to be able to tell a measured decision from one
    /// taken to make a run go green.
    #[test]
    fn a_sharded_target_carries_its_reason() {
        for target in TARGETS {
            if let Spread::Sharded(reason) = target.spread {
                assert!(
                    !reason.trim().is_empty(),
                    "{} is sharded with no reason",
                    target.package
                );
            }
        }
    }

    /// Sharding deals the names one test binary reported, so a target whose
    /// scope builds several would have `--exact` filters applied to each of
    /// them and could run a name more than once.
    #[test]
    fn a_sharded_target_is_confined_to_one_test_binary() {
        for target in TARGETS {
            if matches!(target.spread, Spread::Sharded(_)) {
                assert!(
                    target.scope.is_one_binary(),
                    "{} is sharded but its scope builds more than one test binary",
                    target.package
                );
            }
        }
    }

    /// A sharded crate's integration test is a binary of its own, so it never
    /// shares a listing with the library beside it.
    #[test]
    fn an_integration_test_scope_names_its_own_binary() {
        let test = Scope::Test {
            name: "kernel_main",
            reason: "beside the sharded library",
        };
        assert!(test.is_one_binary());
        assert_eq!(test.binary(), Some("kernel_main"));
        assert!(test.skip_patterns().is_empty());
        assert_eq!(Scope::LibOnly("library").binary(), Some("lib"));
        assert_eq!(Scope::AllTargets.binary(), None);
        assert!(!Scope::AllTargets.is_one_binary());
    }

    #[test]
    fn a_listing_yields_its_names() {
        let listing = "dma::tests::a: test\ndma::tests::b: test\n\n2 tests, 0 benchmarks\n";
        assert_eq!(
            parse_listing(listing).expect("two names"),
            ["dma::tests::a", "dma::tests::b"]
        );
    }

    #[test]
    fn a_singular_listing_yields_its_one_name() {
        let listing = "m::only: test\n\n1 test, 0 benchmarks\n";
        assert_eq!(parse_listing(listing).expect("one name"), ["m::only"]);
    }

    /// The whole point of the cross-check: a listing whose names no longer
    /// parse must fail the stage, never shard a subset of them.
    #[test]
    fn a_listing_that_disagrees_with_its_own_count_is_refused() {
        let drifted = "dma::tests::a -> test\ndma::tests::b -> test\n\n2 tests, 0 benchmarks\n";
        let err = parse_listing(drifted).expect_err("names that no longer parse");
        assert!(err.contains("declares 2 tests"), "{err}");

        let countless = "dma::tests::a: test\n";
        assert!(parse_listing(countless)
            .expect_err("no declared count")
            .contains("no test count"));

        let empty = "\n0 tests, 0 benchmarks\n";
        assert!(parse_listing(empty)
            .expect_err("nothing to interpret")
            .contains("no tests to interpret"));
    }

    /// The partition must lose nothing: a name dropped here is a test the
    /// stage never interprets while still reporting success.
    #[test]
    fn dealing_covers_every_name_exactly_once() {
        let names: Vec<String> = (0..37).map(|n| format!("m::t{n}")).collect();
        for ways in [1usize, 2, 5, 8, 37, 64] {
            let shards = deal(names.clone(), ways);
            assert!(shards.len() <= names.len());
            assert!(shards.iter().all(|shard| !shard.is_empty()));
            let mut dealt: Vec<String> = shards.into_iter().flatten().collect();
            dealt.sort();
            let mut expected = names.clone();
            expected.sort();
            assert_eq!(dealt, expected, "ways = {ways}");
        }
    }

    /// Round-robin keeps the shards within one test of each other, so no
    /// shard is handed the tail of a long listing on its own.
    #[test]
    fn dealing_balances_the_shards() {
        let names: Vec<String> = (0..37).map(|n| format!("m::t{n}")).collect();
        let shards = deal(names, 8);
        assert_eq!(shards.len(), 8);
        let longest = shards.iter().map(Vec::len).max().unwrap_or(0);
        let shortest = shards.iter().map(Vec::len).min().unwrap_or(0);
        assert!(longest - shortest <= 1, "{shortest}..{longest}");
    }

    /// However few cores the host has, no shard holds more than the bound, and
    /// every core still gets a shard wherever there are tests enough.
    #[test]
    fn a_shard_never_holds_more_than_its_bound() {
        for tests in [1usize, 63, 64, 65, 500, 2279, 10_000] {
            let names: Vec<String> = (0..tests).map(|n| format!("m::t{n}")).collect();
            for cores in [1usize, 2, 4, 16, 24, 128] {
                let shards = deal(names.clone(), shard_count(tests, cores));
                assert!(
                    shards.iter().all(|shard| shard.len() <= SHARD_TESTS),
                    "{tests} tests on {cores} cores"
                );
                assert!(
                    shards.len() >= cores.min(tests),
                    "{tests} tests on {cores} cores"
                );
            }
        }
    }

    /// A suite dealt by its size is dealt alike on every host with fewer
    /// cores than it has shards, so the shard a slower runner overruns is the
    /// one a developer replays.
    #[test]
    fn a_large_suite_is_dealt_alike_whatever_the_host() {
        let names: Vec<String> = (0..2279).map(|n| format!("m::t{n}")).collect();
        let reference = deal(names.clone(), shard_count(names.len(), 1));
        for cores in [2usize, 4, 16, 24] {
            assert_eq!(
                deal(names.clone(), shard_count(names.len(), cores)),
                reference,
                "{cores} cores"
            );
        }
    }

    /// A single name still yields a runnable shard whatever the host reports,
    /// and an empty listing yields no shard to run rather than a shard with
    /// no filter, which libtest would read as "run everything".
    #[test]
    fn dealing_is_total_at_the_edges() {
        let shards = deal(vec!["m::only".to_string()], 16);
        assert_eq!(shards.len(), 1);
        assert_eq!(shards[0].len(), 1);
        assert!(deal(Vec::new(), 16).is_empty());
    }

    /// Every target must name a real workspace package, and no *build* twice.
    ///
    /// A package may appear more than once — one entry per feature set, where
    /// its `unsafe` is split across features, or per test binary, where its
    /// library is sharded — so the identity a duplicate would waste the
    /// interpreter on is the build and the binary, not the name alone.
    #[test]
    fn the_registry_is_distinct() {
        for (index, target) in TARGETS.iter().enumerate() {
            assert!(target.package.starts_with("tairix-"), "{}", target.package);
            assert!(!target.description.is_empty());
            for other in &TARGETS[index + 1..] {
                let overlaps = target.scope.binary().is_none()
                    || other.scope.binary().is_none()
                    || target.scope.binary() == other.scope.binary();
                assert!(
                    (target.package, target.features) != (other.package, other.features)
                        || !overlaps,
                    "{} is registered twice for the same build and test binary",
                    target.package
                );
            }
        }
    }
}
