//! CCOMPAT stage CC3 fixture program: a minimal, separately-linked C-ABI
//! program that proves the spawn round-trip end to end.
//!
//! The C-ABI vertical (`tests/integration/c_abi_vertical`) spawns it through
//! the production spawn with the argument vector `["cc3", "<N>"]`. Control
//! arrives at crt0's `_start`
//! (`tairix_crt0`), which marshals the kernel's startup vector into C
//! `argc`/`argv`/`envp`, installs the stack canary, and calls the [`main`]
//! below. `main` parses `argv[1]` as a decimal integer and returns it; crt0
//! routes that return value through the `exit` syscall
//! (`tairix_abi_sys::sys_exit`). The vertical requires the reaped status to
//! be `N`, proving argv marshalling and program teardown across the whole
//! curated *System runtime / C ABI* class.
//!
//! Its whole system interface is `tairix-crt0` and `tairix-abi-sys`, beside
//! only `tairix-digits`' pure parsing; it links no architecture crate, so its
//! `_start` is crt0's program entry trampoline, not a kernel boot vector (the
//! two would collide). It is built position-
//! independent and converted to an `rxe` blob by the consuming test's build
//! script.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

// --- Freestanding C-ABI program -----------------------------------------
#[cfg(freestanding)]
mod program {
    use core::ffi::{c_char, c_int, CStr};
    use core::panic::PanicInfo;

    // The program's entry point is crt0's `_start` (`tairix_crt0`), but the
    // program never names the crate in a Rust path — crt0 only provides the
    // startup trampoline that *calls into* this program, not the other way
    // round. rustc links a dependency's rlib only when the crate is
    // referenced, so without this `extern crate` the crt0 rlib (and its
    // `_start`) would be dropped from the link and the entry point would be
    // undefined. Naming it here forces the rlib onto the link line; the link
    // script's `ENTRY(_start)` then roots the trampoline. The crate is named
    // solely for its link-time side effect, so the rust-2018 "unused extern
    // crate" idiom lint does not apply.
    #[allow(unused_extern_crates)]
    extern crate tairix_crt0;

    /// Exit code returned when the program is spawned without the single
    /// decimal argument it expects (`argc < 2`). A reserved, fail-closed
    /// value distinct from the small codes the round-trip exercises.
    const EXIT_MISSING_ARG: c_int = 71;

    /// Exit code returned when `argv[1]` is not a well-formed non-negative
    /// decimal integer in range. Also reserved and fail-closed.
    const EXIT_BAD_ARG: c_int = 72;

    /// Program entry point, called by crt0 once the C runtime is set up.
    ///
    /// Parses the C argument vector's `[1]` entry as a non-negative decimal
    /// integer and returns it as the program's exit code. crt0 routes the
    /// return value through the `exit` syscall.
    ///
    /// # Safety
    ///
    /// `arg_vector` must be a valid NULL-terminated array of at least
    /// `arg_count` NUL-terminated C strings, as crt0 guarantees by
    /// construction.
    #[no_mangle]
    pub unsafe extern "C" fn main(
        arg_count: c_int,
        arg_vector: *const *const c_char,
        _envp: *const *const c_char,
    ) -> c_int {
        if arg_count < 2 || arg_vector.is_null() {
            return EXIT_MISSING_ARG;
        }
        // SAFETY: the caller guarantees entry `[1]` is a valid C string
        // pointer (`arg_count >= 2`); the vector is a readable array of
        // `arg_count` pointers.
        let decimal_arg = unsafe { *arg_vector.add(1) };
        if decimal_arg.is_null() {
            return EXIT_MISSING_ARG;
        }
        // SAFETY: `decimal_arg` is a NUL-terminated C string by crt0's
        // contract, which lives for the program's run.
        let digits = unsafe { CStr::from_ptr(decimal_arg) }.to_bytes();
        tairix_digits::decimal::parse(digits)
            .and_then(|value| c_int::try_from(value).ok())
            .unwrap_or(EXIT_BAD_ARG)
    }

    /// Panic handler: a hosted program has no unwinder, so a panic is an
    /// unrecoverable fault. Terminate through the `exit` syscall with the
    /// reserved bad-argument code rather than returning to corrupt state
    /// (fail closed). The program is written to be
    /// panic-free; this exists only to satisfy the `no_std` contract.
    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        tairix_abi_sys::sys_exit(EXIT_BAD_ARG)
    }
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program is an
// inert binary so the workspace tooling still covers this crate; the
// freestanding C-ABI body above compiles only for the native targets.
#[cfg(not(freestanding))]
fn main() {}
