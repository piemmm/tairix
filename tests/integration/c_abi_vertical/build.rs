//! The cc3 program, the cc5 C program, and what the C source defines that the
//! kernel side must agree with, for the target this crate is.

use std::fmt::Write as _;
use std::path::Path;

use tairix_itest_harness::c_program::{emit_c_programs, CProgram};
use tairix_itest_harness::program_fixture::{emit_images, write_fixture, Image};

/// The C source, relative to the workspace root.
const CC5_SOURCE: &str = "tests/integration/cc5_program/csrc/main.c";

fn main() {
    tairix_itest_harness::emit_target_cfg();
    let tag = &tairix_kernel_syscall::SYSCALL_TABLE_HASH;
    emit_images(
        "program_rxe.rs",
        tag,
        &[Image {
            name: "CC3_RXE",
            description: "the cc3 program",
            package: "tairix-test-cc3-program",
        }],
    );
    emit_c_programs(
        "c_program_rxe.rs",
        tag,
        &[CProgram {
            name: "CC5_RXE",
            description: "the cc5 C program",
            source: CC5_SOURCE,
            runtime: "tairix-test-cc5-program",
        }],
    );
    emit_defines();
}

/// The value `name` is `#define`d to in `source`.
fn define<'s>(source: &'s str, name: &str) -> &'s str {
    source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("#define "))
        .find_map(|rest| {
            let (key, value) = rest.split_once(char::is_whitespace)?;
            (key == name).then(|| value.trim())
        })
        .unwrap_or_else(|| panic!("{CC5_SOURCE} defines no {name}"))
}

/// `EXIT_OK`, `CLOCK_SENTINEL` and `PROBE_CAP` as the C source defines them,
/// so the kernel side reads the one definition rather than a copy.
fn emit_defines() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let source_path = Path::new(&manifest_dir).join("../../..").join(CC5_SOURCE);
    let source = std::fs::read_to_string(&source_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", source_path.display()));
    let exit_ok = define(&source, "EXIT_OK");
    let sentinel = define(&source, "CLOCK_SENTINEL")
        .trim_end_matches(['U', 'L', 'u', 'l'])
        .strip_prefix("0x")
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .unwrap_or_else(|| panic!("{CC5_SOURCE}'s CLOCK_SENTINEL is no 64-bit hex value"));
    let cap = define(&source, "PROBE_CAP")
        .strip_prefix("TAIRIX_CAP_")
        .unwrap_or_else(|| panic!("{CC5_SOURCE}'s PROBE_CAP names no capability"));
    let mut out = String::from(tairix_itest_harness::program_fixture::BANNER);
    let _ = writeln!(
        out,
        "/// The status the C program ends with when every check passes."
    );
    let _ = writeln!(out, "pub const EXIT_OK: i32 = {exit_ok};");
    let _ = writeln!(
        out,
        "/// The reading the C program requires of `clock_get`."
    );
    let _ = writeln!(
        out,
        "pub const CLOCK_SENTINEL: u64 = 0x{:04x}_{:04x}_{:04x}_{:04x};",
        sentinel >> 48,
        (sentinel >> 32) & 0xFFFF,
        (sentinel >> 16) & 0xFFFF,
        sentinel & 0xFFFF
    );
    let _ = writeln!(
        out,
        "/// The capability the C program queries and must find held."
    );
    let _ = writeln!(
        out,
        "pub const PROBE_CAP: tairix_abi::CapabilityId = tairix_abi::CapabilityId::{cap};"
    );
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    write_fixture(&Path::new(&out_dir).join("cc5_defines.rs"), &out);
}
