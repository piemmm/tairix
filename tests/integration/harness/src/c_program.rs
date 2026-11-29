//! The C-program fixture step of a build script.
//!
//! A C source is compiled with the audited, version-pinned host toolchain
//! (`tools/cc`) against the generated `include/` headers, linked with the one
//! program link script against the static archive of the Rust package that is
//! its startup and runtime, and converted to an `rxe` for the target cargo is
//! building.

use std::fs;
use std::path::Path;

use tairix_abi::syscall::SYSCALL_TABLE_HASH_LEN;
use tairix_cc::{CTarget, CompileRequest, LinkRequest, Toolchain};

use crate::pie::{run_ld, workspace_root, PieArch};
use crate::program_fixture::{push_rxe_blob, write_fixture, GuestBuild};

/// One C program a vertical embeds.
pub struct CProgram<'a> {
    /// The Rust constant its image is emitted as.
    pub name: &'a str,
    /// What the constant's rustdoc calls it.
    pub description: &'a str,
    /// Its source, relative to the workspace root.
    pub source: &'a str,
    /// The Rust package whose static archive is its startup and runtime.
    pub runtime: &'a str,
}

/// Emit `programs`, built for the freestanding target cargo is building, to
/// `OUT_DIR/{file}` with `cfi_tag` stamped in and required of their loader;
/// empty images on the host.
///
/// # Panics
///
/// When the toolchain is unavailable, a compile, link or conversion fails, or
/// cargo set no manifest or output directory: a build script must fail
/// loudly rather than embed nothing.
pub fn emit_c_programs(
    file: &str,
    cfi_tag: &[u8; SYSCALL_TABLE_HASH_LEN],
    programs: &[CProgram<'_>],
) {
    let crate::program_fixture::BuildEnv {
        manifest_dir,
        out_dir,
        arch,
    } = crate::program_fixture::BuildEnv::read();
    // Each image links through the runtime's script and includes the
    // generated headers, neither of which its source names.
    println!("cargo:rerun-if-changed={}", crate::pie::run_ld().display());
    println!(
        "cargo:rerun-if-changed={}",
        workspace_root().join("include").display()
    );
    let toolchain = arch.map(|_| {
        let toolchain =
            Toolchain::discover().unwrap_or_else(|e| panic!("C toolchain unavailable: {e}"));
        for line in toolchain.audit_lines() {
            println!("cargo:warning=tairix-cc: {line}");
        }
        toolchain
    });
    let mut out = String::from(crate::program_fixture::BANNER);
    for program in programs {
        let source = workspace_root().join(program.source);
        println!("cargo:rerun-if-changed={}", source.display());
        let rxe = match (arch, &toolchain) {
            (Some(arch), Some(toolchain)) => build(
                &Build {
                    manifest_dir: manifest_dir.trim_end_matches('/'),
                    out_dir: &out_dir,
                    arch,
                    toolchain,
                },
                program,
                &source,
                cfi_tag,
            ),
            _ => Vec::new(),
        };
        push_rxe_blob(&mut out, program.name, program.description, &rxe);
    }
    write_fixture(&Path::new(&out_dir).join(file), &out);
}

/// Where and with what one build script's C programs are built.
struct Build<'a> {
    manifest_dir: &'a str,
    out_dir: &'a str,
    arch: PieArch,
    toolchain: &'a Toolchain,
}

fn build(
    with: &Build<'_>,
    program: &CProgram<'_>,
    source: &Path,
    cfi_tag: &[u8; SYSCALL_TABLE_HASH_LEN],
) -> Vec<u8> {
    let Build {
        manifest_dir,
        out_dir,
        arch,
        toolchain,
    } = *with;
    let target = match arch {
        PieArch::Aarch64 => CTarget::Aarch64,
        PieArch::Riscv64 => CTarget::Riscv64,
        PieArch::X86_64 => CTarget::X86_64,
    };
    let runtime = GuestBuild {
        manifest_dir,
        out_dir,
        arch,
        package: program.runtime,
    }
    .static_archive();
    let object = Path::new(out_dir).join(format!("{}.o", program.name));
    toolchain
        .compile(&CompileRequest {
            target,
            source,
            object: &object,
            include_dirs: &[&workspace_root().join("include")],
        })
        .unwrap_or_else(|e| panic!("compiling {} failed: {e}", source.display()));
    let elf_path = Path::new(out_dir).join(format!("{}.elf", program.name));
    toolchain
        .link(&LinkRequest {
            target,
            objects: &[&object],
            archives: &[&runtime],
            linker_script: &run_ld(),
            output: &elf_path,
        })
        .unwrap_or_else(|e| panic!("linking {} failed: {e}", source.display()));
    let elf = fs::read(&elf_path).unwrap_or_else(|e| panic!("read {}: {e}", elf_path.display()));
    crate::elf2rxe::elf_to_rxe(&elf, cfi_tag, crate::USER_IMAGE_BIAS)
        .unwrap_or_else(|e| panic!("convert {} into an rxe: {e:?}", elf_path.display()))
}
