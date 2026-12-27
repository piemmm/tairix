//! `cargo xtask loom` — model-check the concurrent protocols [`TARGETS`]
//! enrols over every thread interleaving.
//!
//! A test suite runs whichever interleaving the host scheduler happened to
//! pick; it cannot say that *no* interleaving loses a wake-up or drops an
//! `Acquire`/`Release` pairing. `loom` can: it substitutes its own atomics
//! and cell for `core`'s and replays the model under every ordering the
//! memory model permits, so a missed edge is a reported counterexample rather
//! than a flake somebody sees once a year.
//!
//! It is a separate stage because it cannot ride the ordinary test pass: a
//! crate that swaps its own atomics for loom's needs a `--cfg loom`
//! whole-crate rebuild, and building the production crate that way would make
//! every other consumer of it wrong. A crate whose protocol is generic over
//! the word it runs on is modelled through a feature instead: its harness
//! supplies loom-backed words and the graph builds as usual.
//!
//! Code behind the loom cfg or feature builds in this stage alone, which no
//! lint pass sees, so the stage builds it refusing warnings.
//!
//! The stage exists at all because the harness it drives had stopped
//! compiling and nothing noticed — the models are only worth writing if
//! something runs them.

use std::ffi::OsString;
use std::process::Command;

use crate::commands::filter::Filter;
use crate::commands::libtest::Account;
use crate::commands::parallel::{self, Job};
use crate::Context;

/// One crate whose protocols carry loom models.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Target {
    /// Workspace package (`cargo test -p`).
    pub package: &'static str,
    /// The package's directory, relative to the workspace root.
    pub dir: &'static str,
    /// The `tests/` harness holding its models.
    pub harness: &'static str,
    /// How the harness reaches loom's types.
    pub build: Build,
    /// Why this crate's correctness needs an interleaving oracle.
    pub description: &'static str,
}

/// How a harness is built against loom.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Build {
    /// Built under `--cfg loom`, which swaps loom's atomics into every crate
    /// of the build that reaches its atomics through a loom shim, `lib/sync`'s
    /// primitives among them.
    SwappedAtomics,
    /// The models drive generic code over loom's types themselves, so only
    /// this feature, which links loom, is needed.
    Feature(&'static str),
}

/// The crates carrying loom models.
pub const TARGETS: &[Target] = &[
    Target {
        package: "tairix-sync",
        dir: "lib/sync",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the spin/MCS/RW locks, the seqlock, the set-once cell, the \
                      bit claims, and the doorbell",
    },
    Target {
        package: "tairix-abi",
        dir: "lib/abi",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the shared PCM and frame rings' release/acquire publication, \
                      which a total-store-ordered host would pass with both \
                      orderings downgraded to Relaxed, a frame taken past the \
                      stale ones shed ahead of it, and a reading pass bounded \
                      to a ring's worth against a producer that keeps it full",
    },
    Target {
        package: "tairix-kernel-sched-api",
        dir: "kernel/sched/api",
        harness: "loom",
        build: Build::Feature("loom"),
        description: "the park/unpark handshake: a park and the wake racing it, \
                      a wake owed to a later park, and a stop around both",
    },
    Target {
        package: "tairix-arch-api",
        dir: "kernel/arch/api",
        harness: "loom",
        build: Build::Feature("loom"),
        description: "the lock-free page-table protocol: a table linked under a \
                      walk that follows it, a fault-time leaf update racing \
                      an unmap, and two fix-ups of one leaf; and the \
                      secondary-start handshake: an answer racing the \
                      withdrawal on one compare-and-swap, and a core waiting \
                      on the verdict that took its answer",
    },
    Target {
        package: "tairix-kernel-mem",
        dir: "kernel/mem",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the frame allocator: two allocations never share a frame, \
                      and an allocation and free on each of two threads returns \
                      every frame",
    },
    Target {
        package: "tairix-kernel-ipc",
        dir: "kernel/ipc",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "a port's lock-free send fast path against its destroy: no \
                      delivered message outlives the drain, and a port seen \
                      closed stays closed; no thread waiting for room or an \
                      answer is stranded by the drain, answer or withdrawal \
                      racing its wait; a freed slot is held by the one thread \
                      it was handed to, and one left unused passes to a \
                      sibling looking for room as it is let go of; an answer \
                      whose await is abandoned as it lands reaches the reapers \
                      either way; and a wait for budget never sleeps through \
                      the release it waits for",
    },
    Target {
        package: "tairix-kernel-irq",
        dir: "kernel/irq",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "a line a kernel service shares with a driver: two sharers \
                      coming back at once bring the line back, a silence \
                      racing its driver's take is told once and keeps the \
                      count of silenced sharers true, a fire landing as the \
                      service settles is judged by its own instant, and a \
                      service going idle as its driver comes back brings the \
                      line back",
    },
    Target {
        package: "tairix-kernel-sched-mlfq",
        dir: "kernel/sched/mlfq",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the run queue's lock-free deque: each task goes to exactly \
                      one party, never lost and never duplicated",
    },
    Target {
        package: "tairix-collections",
        dir: "lib/collections",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the shared slice's holder count: the last holder frees the \
                      block once, after every other holder's use of it, and a \
                      holder made from another keeps it as the first lets go",
    },
    Target {
        package: "tairix-abi-trap",
        dir: "lib/abi-trap",
        harness: "loom",
        build: Build::SwappedAtomics,
        description: "the host futex's wait table: a wake after its word \
                      changes is never lost, and wakes of one reach as many \
                      waiters",
    },
    Target {
        package: "tairix-parallel",
        dir: "lib/parallel",
        harness: "loom",
        build: Build::Feature("loom"),
        description: "the slot an ordered dispatch's pieces park on: a wait \
                      never sleeps through the write it waits for and reads \
                      it, and of two writes one lands",
    },
    Target {
        package: "tairix-openmicro",
        dir: "userland/apps/openmicro",
        harness: "loom",
        build: Build::Feature("loom"),
        description: "a device lane's runner against the machine: every input \
                      lands where it lands, no device is run past the time the \
                      machine has said or a restored time, the machine never \
                      waits for good, and a lane let go ends its runner",
    },
];

/// The cfg that swaps `core`'s atomics for the model checker's. Applied with
/// the caller's flags, so it forces a rebuild of the target crate and its
/// dependents into a scratch profile of their own.
const LOOM_CFG: [&str; 2] = ["--cfg", "loom"];

/// Refuses the warnings of the code only this stage builds.
const DENY_WARNINGS: [&str; 2] = ["-D", "warnings"];

/// Parsed `loom` arguments.
pub struct Options {
    /// The packages the run is restricted to.
    packages: Filter,
    /// List the targets and exit.
    list: bool,
}

/// Parse `--package <name>`, once for each package, and `--list`.
pub fn parse(args: &[OsString]) -> Result<Options, String> {
    let mut opts = Options {
        packages: Filter::default(),
        list: false,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str() {
            Some("--list") => opts.list = true,
            Some("--package" | "-p") => opts.packages.take("loom", "--package", &mut rest)?,
            _ => {
                return Err(format!(
                    "loom: unexpected argument {}; usage: cargo xtask loom \
                     [--package <name>]... [--list]",
                    arg.display()
                ))
            }
        }
    }
    Ok(opts)
}

/// The targets a run covers, honouring `--package`.
fn selected(opts: &Options) -> Result<Vec<&'static Target>, String> {
    opts.packages
        .named("loom", "--package", TARGETS, |t| t.package)
}

/// Model-check every selected crate, failing closed.
///
/// # Errors
/// A usage error, a `--list` stdout cannot take, or any harness that fails to
/// build or whose model reports a counterexample.
pub fn run(ctx: &Context, args: &[OsString]) -> Result<(), String> {
    let opts = parse(args)?;
    if opts.list {
        for target in TARGETS {
            outln!("{:<24} {}", target.package, target.description)?;
        }
        return Ok(());
    }
    let jobs: Vec<Job> = selected(&opts)?.iter().map(|t| job_for(ctx, t)).collect();
    let concurrency = parallel::default_concurrency(jobs.len());
    parallel::run(&ctx.children, jobs, concurrency)
}

/// One package's model-checked harness, held to running every model in it.
fn job_for(ctx: &Context, target: &Target) -> Job {
    Job::new(format!("loom {}", target.package), command_for(ctx, target))
        .accounted(Account::Everything)
}

/// The command that builds and runs one package's harness.
fn command_for(ctx: &Context, target: &Target) -> Command {
    let mut cmd: Command = ctx.cargo();
    // Release: loom replays a model thousands of times, and a debug build
    // spends the stage's whole budget in the interpreter's own bookkeeping.
    cmd.args([
        "test",
        "-p",
        target.package,
        "--test",
        target.harness,
        "--release",
        "--locked",
    ]);
    match target.build {
        Build::SwappedAtomics => {
            crate::rustflags::add(&mut cmd, &[LOOM_CFG, DENY_WARNINGS].concat());
        }
        Build::Feature(feature) => {
            cmd.args(["--features", feature]);
            crate::rustflags::add(&mut cmd, &DENY_WARNINGS);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::{command_for, job_for, parse, selected, Build, TARGETS};
    use crate::children::Children;
    use crate::commands::libtest::Account;
    use crate::rustflags::tests::flags_of;
    use crate::Context;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    /// Every harness is built with the stage's flags after the caller's, as
    /// cargo reads them, refusing warnings: a swapped one carries `--cfg loom`
    /// too, without which it builds empty and the stage models nothing.
    #[test]
    fn every_harness_carries_the_stage_s_flags_after_the_caller_s() {
        let ctx = Context {
            workspace_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            cargo: OsString::from("true"),
            children: Arc::new(Children::new(None)),
        };
        let swapped_close = "--cfg\u{1f}loom\u{1f}-D\u{1f}warnings";
        for target in TARGETS {
            let (encoded, removes_plain) = flags_of(&command_for(&ctx, target));
            let encoded = encoded.unwrap_or_default();
            let stage_flags_close = match target.build {
                Build::SwappedAtomics => encoded.ends_with(swapped_close),
                Build::Feature(_) => {
                    encoded.ends_with("-D\u{1f}warnings") && !encoded.ends_with(swapped_close)
                }
            };
            assert!(stage_flags_close, "{}: {encoded:?}", target.package);
            assert!(removes_plain, "{}", target.package);
        }
    }

    /// Every model of every target runs, none ignored or filtered.
    #[test]
    fn every_loom_job_is_held_to_running_every_model() {
        let ctx = Context {
            workspace_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            cargo: OsString::from("true"),
            children: Arc::new(Children::new(None)),
        };
        for target in TARGETS {
            assert_eq!(
                job_for(&ctx, target).account(),
                Some(Account::Everything),
                "{}",
                target.package
            );
        }
    }

    #[test]
    fn no_arguments_selects_every_target() {
        let opts = parse(&[]).expect("no arguments");
        assert_eq!(selected(&opts).expect("all").len(), TARGETS.len());
    }

    #[test]
    fn a_named_package_selects_only_that_one() {
        let opts = parse(&args(&["--package", "tairix-sync"])).expect("filter");
        let picked = selected(&opts).expect("known package");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].package, "tairix-sync");
    }

    /// Regression: a second name replaced the first, so a run of both
    /// model-checked one and passed.
    #[test]
    fn each_package_named_adds_to_the_run() {
        let asked = ["--package", "tairix-kernel-mem", "-p", "tairix-sync"];
        let opts = parse(&args(&asked)).expect("filter");
        let picked = selected(&opts).expect("known packages");
        let run: Vec<_> = picked.iter().map(|t| t.package).collect();
        assert_eq!(run, ["tairix-sync", "tairix-kernel-mem"]);
    }

    #[test]
    fn an_unknown_package_is_refused_rather_than_silently_running_nothing() {
        for named in [
            &["--package", "nope"][..],
            &["-p", "tairix-sync", "-p", "nope"],
        ] {
            let opts = parse(&args(named)).expect("filter");
            assert!(selected(&opts).is_err());
        }
    }

    #[test]
    fn malformed_arguments_are_refused() {
        assert!(parse(&args(&["--package"])).is_err());
        assert!(parse(&args(&["--what"])).is_err());
    }

    /// Every target must name a harness that exists, or the stage passes by
    /// building nothing — the exact silence this stage was added to end.
    #[test]
    fn every_target_names_a_harness_that_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        for target in TARGETS {
            let path = root
                .join(target.dir)
                .join("tests")
                .join(format!("{}.rs", target.harness));
            assert!(path.exists(), "missing loom harness: {}", path.display());
        }
    }

    /// Every harness gated on loom, under any name, is the one a target runs,
    /// so no model builds empty in every other stage and is model-checked by
    /// none.
    #[test]
    fn every_loom_harness_in_the_workspace_is_enrolled() {
        let root = crate::workspace_root_from_manifest_dir().expect("the workspace root");
        let mut unenrolled = Vec::new();
        for (_, (dir, _)) in crate::commands::feature_lane::workspace_manifests(&root)
            .expect("the workspace manifests")
        {
            let Ok(entries) = std::fs::read_dir(root.join(&dir).join("tests")) else {
                continue;
            };
            for entry in entries {
                let path = entry.expect("a test entry").path();
                let Some(harness) = path
                    .extension()
                    .filter(|extension| *extension == "rs")
                    .and_then(|_| path.file_stem())
                    .and_then(|stem| stem.to_str())
                else {
                    continue;
                };
                let text = std::fs::read_to_string(&path).expect("a test source");
                let gated =
                    text.contains("#![cfg(loom)]") || text.contains("#![cfg(feature = \"loom\")]");
                let enrolled = TARGETS
                    .iter()
                    .any(|target| target.dir == dir && target.harness == harness);
                if gated && !enrolled {
                    unenrolled.push(format!("{dir}/tests/{harness}.rs"));
                }
            }
        }
        assert!(
            unenrolled.is_empty(),
            "loom harnesses no stage runs: {unenrolled:?}"
        );
    }

    /// A harness gated on anything but the switch its build mode sets compiles
    /// to an empty binary, and the stage passes having run nothing.
    #[test]
    fn every_harness_is_gated_on_the_switch_its_build_sets() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        for target in TARGETS {
            let path = root
                .join(target.dir)
                .join("tests")
                .join(format!("{}.rs", target.harness));
            let text = std::fs::read_to_string(&path).expect("harness readable");
            let gate = match target.build {
                Build::SwappedAtomics => String::from("#![cfg(loom)]"),
                Build::Feature(feature) => format!("#![cfg(feature = \"{feature}\")]"),
            };
            assert!(
                text.contains(&gate),
                "{} is not gated by {gate}",
                path.display()
            );
        }
    }
}
