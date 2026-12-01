//! The bare-metal `clippy` passes: lint the code the host pass cannot see.
//!
//! `cargo clippy --workspace --all-targets` builds every crate for the *host*.
//! Almost nothing that actually ships is compiled by that pass: a kernel
//! subsystem, an architecture backend, a driver, a system service and an
//! application body are all reached only when the crate is built for a
//! freestanding triple — most of them literally behind the `freestanding` cfg
//! each crate's `build.rs` sets when `CARGO_CFG_TARGET_OS == "none"`, whose
//! host arm is an inert stub. The image and QEMU stages then *compile* those
//! bodies but never lint them, so a lint in shipped code could never fail CI.
//!
//! This module closes that hole by running the same `-D warnings` clippy once
//! per target over the crates that target is built from. Together with the
//! host pass, every Tier-1 target's configuration is linted.
//!
//! ## The product passes
//!
//! Per freestanding Tier-1 target ([`PieArch`]), one pass per **stratum** of
//! the product tree. The selection is derived, never listed: it is every
//! workspace member the image pipeline cross-compiles — less
//!
//! - **`tools/*`**, host-only build orchestration (this crate included) that
//!   never runs on the machine under test, and
//! - **`tests/*`**, test support rather than product — covered by the vertical
//!   passes below, and
//! - a **foreign architecture backend**: `kernel/arch/<other>` cannot compile
//!   for this target, so only the backend named by [`backend_dir`] and the
//!   architecture-neutral `kernel/arch/api` are in the pass.
//!
//! The stratum split is not cosmetic. Cargo unifies features across every
//! package named in one invocation, so selecting the kernel binary alongside
//! the userland programs turns on the `program` features of their shared
//! dependencies and links `lib/rt`'s `#[global_allocator]` and
//! `#[panic_handler]` into the kernel — a duplicate `panic_impl` lang item.
//! The image pipeline builds the kernel and the programs in separate cargo
//! invocations for exactly that reason; the lint passes mirror it.
//!
//! ## The backend-alone pass
//!
//! Each target's architecture backend is linted once more on its own, with
//! its default features. A QEMU guest built by itself links the backend that
//! way — only its always-compiled core, without the `sched-arch` HAL
//! modules — while every other pass lints it beside the kernel, whose
//! `sched-arch` cargo unifies in. Without this pass a reference from that
//! core into a gated module, or code only a gated module uses, would pass
//! the gate and break the first guest built alone.
//!
//! ## The library-program pass
//!
//! A `lib/*` crate's `program` feature — its runtime half, the transport it
//! calls the kernel through — is otherwise linted only inside a program that
//! turns it on, since the library pass lints the crates without it. A library
//! no program uses yet would then ship a production path nothing compiles, so
//! each library declaring one is linted once more with it on.
//!
//! ## The debug-image pass
//!
//! The kernel stratum is linted twice per target: once as the shippable
//! `installer` image builds it, and once with the debug image's diagnostics
//! features on (`KERNEL_DIAGNOSTICS_FEATURES`). Those bodies exist in no other
//! configuration, so the second pass is the only thing that lints the debug
//! image at all.
//!
//! ## The `wasm32` pass
//!
//! The browser target builds only one piece of product code — its own Arch HAL
//! backend, which no bare-metal triple can compile — so `wasm32` gets a pass
//! over that backend and the architecture-neutral `kernel/arch/api`, plus the
//! browser verticals from `wasm_tests`' own table. Without it the `wasm32`
//! backend would be the one Tier-1 configuration nothing ever lints.
//!
//! ## The QEMU guest passes
//!
//! The QEMU guests are test support rather than product, but their kernels
//! and the programs those kernels embed are freestanding code no host pass
//! can see. Per target, one pass lints every kernel the QEMU stage enrols
//! for it — the same selection, in one invocation, as that stage builds —
//! and another the guest programs: every image a build script in those
//! kernels' dependency closure names to the harness, so an image is linted
//! exactly where a kernel carries it, and every fixture bundle the stage
//! composes into a disk's stores, which runs on any target.
//!
//! `--all-targets` is deliberately absent throughout: a bare-metal target has
//! no test harness, so the unit-test targets cannot link there. The host pass
//! lints those.

use std::ffi::OsString;
use std::path::Path;

use tairix_itest_harness::pie::PieArch;

use super::deps_check::{self, Crate};
use super::{qemu_tests, wasm_tests};
use crate::{Context, LONG_BUILD_COMMAND_TIMEOUT};

/// Lint the shipped product tree for every Tier-1 target.
///
/// `args` are forwarded to clippy after `-D warnings`, exactly as the host
/// pass forwards them.
pub fn run(ctx: &Context, args: &[OsString]) -> Result<(), String> {
    let crates = deps_check::build_graph(&ctx.workspace_root)?;
    let programs = lib_programs(&ctx.workspace_root, &crates)?;
    let program_features = program_features(&programs);
    for &arch in PieArch::ALL {
        for stratum in Stratum::ALL {
            let packages = selection(&crates, arch, stratum);
            lint(ctx, arch.target_triple(), stratum.label(), &packages, args)?;
        }
        lint_with_features(
            ctx,
            arch.target_triple(),
            "lib+program",
            &programs,
            &program_features,
            args,
        )?;
        lint(
            ctx,
            arch.target_triple(),
            "backend",
            &backend(&crates, arch),
            args,
        )?;
        // The kernel again with the debug-image diagnostics on. Those bodies
        // — the lockup detail, the kernel-activity breadcrumb, the
        // task-latency watchdog, the storage bring-up trace — exist in no
        // other configuration, so without this pass the whole debug image is
        // code nothing ever lints. The `installer` image is the pass above.
        let kernel = selection(&crates, arch, Stratum::Kernel);
        lint_with_features(
            ctx,
            arch.target_triple(),
            "kernel+diagnostics",
            &kernel,
            super::KERNEL_DIAGNOSTICS_FEATURES,
            args,
        )?;
        let guests = qemu_tests::packages(arch.target_triple());
        lint(ctx, arch.target_triple(), "qemu guests", &guests, args)?;
        let programs = guest_programs(&ctx.workspace_root, &crates, &guests)?;
        lint(ctx, arch.target_triple(), "guest programs", &programs, args)?;
    }
    let (wasm_target, wasm_verticals) = wasm_tests::packages();
    lint(ctx, wasm_target, "arch", &wasm_arch(&crates), args)?;
    lint(ctx, wasm_target, "verticals", &wasm_verticals, args)
}

/// Build the product's rustdoc for every freestanding Tier-1 target,
/// warnings denied: each stratum, the `lib/*` crates with their `program`
/// feature on, the kernel with the debug image's diagnostics on, and the
/// browser target's backend. The host docs pass never compiles what only a
/// freestanding build does — each port's own crate, the kernel's per-port
/// modules, the programs' bodies, a library's runtime half — so a broken link
/// there would otherwise never fail CI. The lint's backend-alone and QEMU
/// guest passes have none of their own: a backend is documented in its kernel
/// stratum, and a guest is a test fixture.
pub fn document(ctx: &Context) -> Result<(), String> {
    let crates = deps_check::build_graph(&ctx.workspace_root)?;
    let programs = lib_programs(&ctx.workspace_root, &crates)?;
    let program_features = program_features(&programs);
    for &arch in PieArch::ALL {
        let target = arch.target_triple();
        for stratum in Stratum::ALL {
            let packages = selection(&crates, arch, stratum);
            document_with_features(ctx, target, stratum.label(), &packages, "")?;
        }
        document_with_features(ctx, target, "lib+program", &programs, &program_features)?;
        let kernel = selection(&crates, arch, Stratum::Kernel);
        document_with_features(
            ctx,
            target,
            "kernel+diagnostics",
            &kernel,
            super::KERNEL_DIAGNOSTICS_FEATURES,
        )?;
    }
    let (wasm_target, _) = wasm_tests::packages();
    document_with_features(ctx, wasm_target, "arch", &wasm_arch(&crates), "")
}

/// One warnings-denied rustdoc build of `packages` for `target`, with
/// `features` (empty for none) enabled on the selection.
fn document_with_features(
    ctx: &Context,
    target: &str,
    what: &str,
    packages: &[&str],
    features: &str,
) -> Result<(), String> {
    let mut cmd = ctx.cargo();
    cmd.args([
        "doc",
        "--no-deps",
        "--locked",
        "--document-private-items",
        "-Z",
        "rustdoc-mergeable-info",
    ]);
    cmd.args(tairix_itest_harness::pie::cargo_target_args(target));
    if !features.is_empty() {
        cmd.args(["--features", features]);
    }
    cmd.arg("--keep-going");
    for package in packages {
        cmd.args(["-p", package]);
    }
    cmd.env("RUSTDOCFLAGS", super::DOCS_RUSTDOCFLAGS);
    let label = format!("docs-check ({target} {what}: {} pkg)", packages.len());
    ctx.run_with_timeout(&label, cmd, LONG_BUILD_COMMAND_TIMEOUT)
}

/// The feature list turning on each of `programs`' `program` feature.
fn program_features(programs: &[&str]) -> String {
    programs
        .iter()
        .map(|name| format!("{name}/program"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The `lib/*` crates declaring a `program` feature.
fn lib_programs<'a>(root: &Path, crates: &'a [Crate]) -> Result<Vec<&'a str>, String> {
    let mut programs = Vec::new();
    for lib in crates
        .iter()
        .filter(|c| Stratum::of(&c.rel_dir) == Some(Stratum::Lib))
    {
        let manifest = root.join(&lib.rel_dir).join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("target-clippy: cannot read {}: {e}", manifest.display()))?;
        if deps_check::declares_feature(&text, "program") {
            programs.push(lib.name.as_str());
        }
    }
    Ok(programs)
}

/// The guest programs `kernels` run: every package a build script in their
/// dependency closure names to the harness as an image, and every fixture
/// bundle — a program on the user runtime no build script names, which the
/// QEMU stage composes into a disk's stores for whichever target it boots.
fn guest_programs<'a>(
    root: &Path,
    crates: &'a [Crate],
    kernels: &[&str],
) -> Result<Vec<&'a str>, String> {
    let fixtures: Vec<&str> = crates
        .iter()
        .filter(|c| c.rel_dir.starts_with("tests/"))
        .map(|c| c.name.as_str())
        .collect();
    let images = images_of(root, crates, &fixtures)?;
    let mut programs = images_of(root, crates, kernels)?;
    for bundle in crates.iter().filter(|c| {
        c.rel_dir.starts_with("tests/")
            && c.deps.iter().any(|dep| dep == "tairix-rt")
            && !images.contains(&c.name.as_str())
    }) {
        programs.push(bundle.name.as_str());
    }
    programs.sort_unstable();
    programs.dedup();
    Ok(programs)
}

/// The packages a build script in the dependency closure of `seeds` names to
/// the harness to cross-build as an image.
fn images_of<'a>(root: &Path, crates: &'a [Crate], seeds: &[&str]) -> Result<Vec<&'a str>, String> {
    let mut closure: Vec<&Crate> = Vec::new();
    let mut pending: Vec<&str> = seeds.to_vec();
    while let Some(name) = pending.pop() {
        if closure.iter().any(|c| c.name == name) {
            continue;
        }
        let Some(member) = crates.iter().find(|c| c.name == name) else {
            continue;
        };
        closure.push(member);
        pending.extend(member.deps.iter().map(String::as_str));
    }
    let mut images: Vec<&str> = Vec::new();
    for member in closure.iter().filter(|c| c.rel_dir.starts_with("tests/")) {
        let script = root.join(&member.rel_dir).join("build.rs");
        let Ok(text) = std::fs::read_to_string(&script) else {
            continue;
        };
        for name in named_guests(&text) {
            let image = crates.iter().find(|c| c.name == name).ok_or_else(|| {
                format!(
                    "target-clippy: {} cross-builds `{name}`, which is no workspace member",
                    script.display()
                )
            })?;
            if !images.contains(&image.name.as_str()) {
                images.push(image.name.as_str());
            }
        }
    }
    Ok(images)
}

/// The packages a fixture build script hands the harness to cross-build: an
/// image's `package` and a C program's `runtime`.
fn named_guests(script: &str) -> impl Iterator<Item = &str> {
    script.lines().filter_map(|line| {
        let line = line.trim();
        let quoted = line
            .strip_prefix("package: \"")
            .or_else(|| line.strip_prefix("runtime: \""))?;
        quoted.split_once('"').map(|(name, _)| name)
    })
}

/// `arch`'s own architecture backend, by itself.
fn backend(crates: &[Crate], arch: PieArch) -> Vec<&str> {
    crates
        .iter()
        .filter(|c| c.rel_dir == backend_dir(arch))
        .map(|c| c.name.as_str())
        .collect()
}

/// The product crates the browser target builds: its own backend and the
/// architecture-neutral HAL surface.
fn wasm_arch(crates: &[Crate]) -> Vec<&str> {
    crates
        .iter()
        .filter(|c| c.rel_dir == "kernel/arch/api" || c.rel_dir == WASM_BACKEND_DIR)
        .map(|c| c.name.as_str())
        .collect()
}

/// Run one `-D warnings` clippy pass over `packages` built for `target`.
fn lint(
    ctx: &Context,
    target: &str,
    what: &str,
    packages: &[&str],
    args: &[OsString],
) -> Result<(), String> {
    lint_with_features(ctx, target, what, packages, "", args)
}

/// [`lint`], with `features` (empty for none) enabled on the selection.
fn lint_with_features(
    ctx: &Context,
    target: &str,
    what: &str,
    packages: &[&str],
    features: &str,
    args: &[OsString],
) -> Result<(), String> {
    let mut cmd = ctx.cargo();
    cmd.args(["clippy", "--locked"]);
    cmd.args(tairix_itest_harness::pie::cargo_target_args(target));
    if !features.is_empty() {
        cmd.args(["--features", features]);
    }
    // Report every finding in one pass rather than stopping at the first crate
    // that trips: a lint gate a developer has to re-run per error wastes a
    // cross-compile each time.
    cmd.arg("--keep-going");
    for package in packages {
        cmd.args(["-p", package]);
    }
    cmd.args(["--", "-D", "warnings"]);
    cmd.args(args);
    let label = format!("clippy ({target} {what}: {} pkg)", packages.len());
    // A cross-compile of the whole product tree rebuilds `core`/`alloc` through
    // `-Z build-std` on a cold `target/`, which outruns the default budget.
    ctx.run_with_timeout(&label, cmd, LONG_BUILD_COMMAND_TIMEOUT)
}

/// The backend the browser target implements, which no [`PieArch`] builds.
const WASM_BACKEND_DIR: &str = "kernel/arch/wasm32";

/// The `kernel/arch/<dir>` backend that implements `arch`.
///
/// The `match` is the guard: a new [`PieArch`] variant cannot be added without
/// naming the backend that implements it.
const fn backend_dir(arch: PieArch) -> &'static str {
    match arch {
        PieArch::Aarch64 => "kernel/arch/aarch64",
        PieArch::Riscv64 => "kernel/arch/riscv64",
        PieArch::X86_64 => "kernel/arch/x86_64",
    }
}

/// A layer of the product tree that is linted in its own cargo invocation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Stratum {
    /// `kernel/*`: the subsystems, this target's backend, and the kernel binary.
    Kernel,
    /// `lib/*`: the shared `no_std` crates, linted without any program feature.
    Lib,
    /// `drivers/*` and `userland/*`: the programs, as the image build groups them.
    Programs,
}

impl Stratum {
    const ALL: [Self; 3] = [Self::Kernel, Self::Lib, Self::Programs];

    /// How the stratum names itself in the step label.
    const fn label(self) -> &'static str {
        match self {
            Self::Kernel => "kernel",
            Self::Lib => "lib",
            Self::Programs => "programs",
        }
    }

    /// The stratum a workspace member belongs to, or `None` when it is host
    /// build orchestration or test support rather than product.
    fn of(rel_dir: &str) -> Option<Self> {
        match rel_dir.split('/').next().unwrap_or(rel_dir) {
            "kernel" => Some(Self::Kernel),
            "lib" => Some(Self::Lib),
            "drivers" | "userland" => Some(Self::Programs),
            _ => None,
        }
    }
}

/// The packages `arch`'s `stratum` pass lints, in the graph's order.
fn selection(crates: &[Crate], arch: PieArch, stratum: Stratum) -> Vec<&str> {
    crates
        .iter()
        .filter(|c| Stratum::of(&c.rel_dir) == Some(stratum) && backend_applies(&c.rel_dir, arch))
        .map(|c| c.name.as_str())
        .collect()
}

/// True unless `rel_dir` is an architecture backend other than `arch`'s.
fn backend_applies(rel_dir: &str, arch: PieArch) -> bool {
    !rel_dir.starts_with("kernel/arch/")
        || rel_dir == "kernel/arch/api"
        || rel_dir == backend_dir(arch)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real workspace graph, so these assertions are about the tree as it
    /// is rather than a fixture that can drift from it.
    fn graph() -> Vec<Crate> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("xtask sits two levels below the workspace root")
            .to_path_buf();
        deps_check::build_graph(&root).expect("the workspace graph parses")
    }

    /// A library whose `program` feature no program turns on yet is linted
    /// with it on all the same, and nothing outside `lib/` is.
    #[test]
    fn every_library_declaring_a_program_feature_is_linted_with_it() {
        let crates = graph();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("the workspace root");
        let programs = lib_programs(root, &crates).expect("the manifests read");
        assert!(programs.contains(&"tairix-netshare"), "{programs:?}");
        assert!(programs.contains(&"tairix-discovery"), "{programs:?}");
        assert!(!programs.contains(&"tairix-rt"), "{programs:?}");
        for name in &programs {
            let lib = crates.iter().find(|c| c.name == *name).expect("a crate");
            assert!(lib.rel_dir.starts_with("lib/"), "{}", lib.rel_dir);
        }
    }

    /// Every directory `arch` lints, across all of its strata.
    fn dirs_of(crates: &[Crate], arch: PieArch) -> Vec<&str> {
        let picked: Vec<&str> = Stratum::ALL
            .iter()
            .flat_map(|&s| selection(crates, arch, s))
            .collect();
        crates
            .iter()
            .filter(|c| picked.contains(&c.name.as_str()))
            .map(|c| c.rel_dir.as_str())
            .collect()
    }

    /// The kernel binary and the userland programs must never share a cargo
    /// invocation: cargo would unify their features and link `lib/rt`'s
    /// allocator and panic handler into the kernel, a duplicate lang item.
    #[test]
    fn the_kernel_and_the_programs_are_linted_separately() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let kernel = selection(&crates, arch, Stratum::Kernel);
            let programs = selection(&crates, arch, Stratum::Programs);
            assert!(kernel.contains(&"tairix-kernel"));
            assert!(!programs.contains(&"tairix-kernel"));
            assert!(programs.contains(&"tairix-elsh"));
            assert!(!kernel.contains(&"tairix-elsh"));
            // `lib/rt` is the crate whose allocator collides; it is linted on
            // its own, with no program feature turned on by a sibling.
            assert!(selection(&crates, arch, Stratum::Lib).contains(&"tairix-rt"));
        }
    }

    /// The backend-alone pass is exactly the target's own backend, so nothing
    /// named beside it can unify a feature into it.
    #[test]
    fn the_backend_pass_lints_the_backend_alone() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let alone = backend(&crates, arch);
            assert_eq!(
                alone.len(),
                1,
                "{} backend pass {alone:?}",
                arch.target_triple()
            );
            let dir = crates
                .iter()
                .find(|c| alone.contains(&c.name.as_str()))
                .map(|c| c.rel_dir.as_str());
            assert_eq!(dir, Some(backend_dir(arch)));
        }
    }

    /// A crate belongs to exactly one stratum, so no pass repeats another's
    /// work and none is silently skipped.
    #[test]
    fn the_strata_partition_the_product_tree() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let mut seen: Vec<&str> = Vec::new();
            for &stratum in &Stratum::ALL {
                for package in selection(&crates, arch, stratum) {
                    assert!(!seen.contains(&package), "{package} linted twice");
                    seen.push(package);
                }
            }
            assert_eq!(seen.len(), dirs_of(&crates, arch).len());
        }
    }

    /// Host-only orchestration and test support are never cross-compiled, so
    /// linting them for a bare-metal triple would lint a configuration that
    /// does not exist. Before the target passes were added, the whole product
    /// tree went unlinted instead.
    #[test]
    fn no_pass_lints_host_orchestration_or_test_support() {
        let crates = graph();
        for &arch in PieArch::ALL {
            for dir in dirs_of(&crates, arch) {
                assert!(
                    Stratum::of(dir).is_some(),
                    "{dir} is not cross-compiled for {}",
                    arch.target_triple()
                );
            }
        }
    }

    /// Every pass covers the shipped strata; a stratum silently missing from
    /// the selection would be a hole in the gate.
    #[test]
    fn every_pass_covers_the_shipped_strata() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let dirs = dirs_of(&crates, arch);
            for stratum in ["lib/", "kernel/", "drivers/", "userland/"] {
                assert!(
                    dirs.iter().any(|d| d.starts_with(stratum)),
                    "{} lints no {stratum} crate",
                    arch.target_triple()
                );
            }
        }
    }

    /// A backend only compiles for its own target; `kernel/arch/api` is
    /// architecture-neutral and belongs in every pass.
    #[test]
    fn a_pass_takes_only_its_own_architecture_backend() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let dirs = dirs_of(&crates, arch);
            assert!(dirs.contains(&"kernel/arch/api"));
            assert!(dirs.contains(&backend_dir(arch)));
            for &other in PieArch::ALL {
                if other != arch {
                    assert!(
                        !dirs.contains(&backend_dir(other)),
                        "{} must not lint {}",
                        arch.target_triple(),
                        backend_dir(other)
                    );
                }
            }
            // No bare-metal triple can compile the browser backend.
            assert!(!dirs.contains(&WASM_BACKEND_DIR));
        }
    }

    /// The guest programs of `arch`'s enrolled kernels.
    fn programs_of(crates: &[Crate], arch: PieArch) -> Vec<&str> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("the workspace root");
        let kernels = qemu_tests::packages(arch.target_triple());
        guest_programs(root, crates, &kernels).expect("every named guest is a member")
    }

    /// Every program a guest kernel runs on the user runtime is linted on a
    /// target that carries it, so none ships unlinted.
    #[test]
    fn every_guest_program_is_linted_where_a_kernel_embeds_it() {
        let crates = graph();
        let linted: Vec<&str> = PieArch::ALL
            .iter()
            .flat_map(|&arch| programs_of(&crates, arch))
            .collect();
        let programs = crates.iter().filter(|c| {
            c.rel_dir.starts_with("tests/integration/") && c.deps.iter().any(|d| d == "tairix-rt")
        });
        for program in programs {
            assert!(
                linted.contains(&program.name.as_str()),
                "{} is linted on no target",
                program.name
            );
        }
    }

    /// A program built for one architecture alone is linted there and nowhere
    /// else, where it is not a program at all.
    #[test]
    fn a_program_is_linted_only_where_a_kernel_carries_it() {
        let crates = graph();
        let tp = "tairix-test-tp-probe";
        assert!(programs_of(&crates, PieArch::Riscv64).contains(&tp));
        assert!(!programs_of(&crates, PieArch::Aarch64).contains(&tp));
        assert!(!programs_of(&crates, PieArch::X86_64).contains(&tp));
    }

    /// The kernel pass is the QEMU stage's own selection, whole.
    #[test]
    fn the_guest_pass_lints_every_kernel_the_qemu_stage_builds() {
        let crates = graph();
        for &arch in PieArch::ALL {
            let kernels = qemu_tests::packages(arch.target_triple());
            assert!(!kernels.is_empty(), "{}", arch.target_triple());
            for kernel in &kernels {
                assert!(crates.iter().any(|c| c.name == *kernel), "{kernel}");
            }
        }
    }

    /// A build script names a guest by the field the harness takes it in.
    #[test]
    fn a_guest_is_read_off_its_image_or_runtime_field() {
        let script =
            "Image {\n    package: \"tairix-a\",\n}\nruntime: \"tairix-b\",\n// package: x\n";
        assert_eq!(
            named_guests(script).collect::<Vec<_>>(),
            ["tairix-a", "tairix-b"]
        );
    }

    /// The browser backend is the one Tier-1 configuration no other pass can
    /// reach, so its own pass must name it; before this stage nothing linted
    /// it at all.
    #[test]
    fn the_browser_backend_has_a_pass_of_its_own() {
        let crates = graph();
        let picked = wasm_arch(&crates);
        let dirs: Vec<&str> = crates
            .iter()
            .filter(|c| picked.contains(&c.name.as_str()))
            .map(|c| c.rel_dir.as_str())
            .collect();
        assert!(dirs.contains(&WASM_BACKEND_DIR));
        assert!(dirs.contains(&"kernel/arch/api"));
        assert_eq!(dirs.len(), 2);
    }
}
