//! The `Run` entry-point binary of the `users` tool — the interactive
//! account-administration client an administrator's shell spawns
//! (`plans/CAPABILITY_USE.md` CU4).
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the
//! Rust userland runtime `tairix-rt` — never the C ABI, which exists
//! solely for programs *not* written in Rust. `tairix-rt` provides
//! `_start`, the per-process stack canary, the panic handler, the
//! `mem_map`-backed global allocator, and the syscall wrappers;
//! `tairix_rt::entry!` names this program's `main`.
//!
//! `main` collects the inherited argument vector (the reserved `-h`/`-?`
//! short-help switches render the tool's own Help document through the
//! shared engine and exit, plans/APPS.md §4; anything else on the command
//! line is a usage error — accounts are administered with commands typed
//! inside the session). It then binds the session library's three seams to
//! production: the
//! inherited standard streams (echo toggled off for password prompts,
//! never a console device), the `users_admin` syscall wrapper (every
//! decision stays kernel-side under the caller's attested identity), and
//! a salt drawn from the kernel CSPRNG through the unprivileged
//! `sys:random` resource. The tool holds no ambient authority: without
//! `CAP_USER_ADMIN` in the account's ceiling every operation is refused
//! at dispatch.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy,
//! and fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    use tairix_abi::{Errno, OpenFlags};
    use tairix_rt::io::{ask_secret, read_edited_line, LineEnd, Stderr, Stdin, Stdout, Write};
    use tairix_users::{Salt, SALT_LEN};
    use tairix_users_cli::{
        parse, print_listing, run_session, AdminChannel, Command, SaltSource, SessionConfig,
        ToolIo, USAGE,
    };
    use tairix_util::secret::{SecretRefusal, WipedBuf};

    /// The inherited-standard-stream terminal: output on fd 1, prompts and
    /// errors on fd 2, lines read from fd 0 by the runtime's one edited-line
    /// read, echo switched off around secrets.
    struct RtIo {
        /// The buffer every line is read into, had at the first.
        line: Vec<u8>,
    }

    /// The longest line a session's command or answer may be.
    const LINE_MAX: usize = 4096;

    impl ToolIo for RtIo {
        fn write_line(&mut self, line: &str) {
            // Terminal output is best-effort: a dropped tail must not abort
            // the session, so the accepted counts are discarded.
            let _ = Stdout.write_all(line.as_bytes());
            let _ = Stdout.write_all(b"\n");
        }

        fn error_line(&mut self, line: &str) {
            let _ = Stderr.write_all(line.as_bytes());
            let _ = Stderr.write_all(b"\n");
        }

        fn read_line(&mut self, prompt: &str) -> Option<String> {
            if self.line.is_empty() {
                let Some(line) = tairix_util::fallible::filled(LINE_MAX, 0u8) else {
                    self.error_line("users: no memory could be had for a line");
                    return None;
                };
                self.line = line;
            }
            loop {
                let _ = Stderr.write_all(prompt.as_bytes());
                let refused = match read_edited_line(&mut Stdin, &mut self.line) {
                    Ok((0, LineEnd::EndOfInput)) => return None,
                    Ok((len, _)) => match core::str::from_utf8(&self.line[..len]) {
                        Ok(line) => {
                            let taken = tairix_util::fallible::concatenated(&[line]);
                            if taken.is_none() {
                                self.error_line("users: no memory could be had for a line");
                            }
                            return taken;
                        }
                        Err(_) => String::from("it is not text"),
                    },
                    // The terminal itself failed: nothing more can be read.
                    Err(errno) if errno != Errno::LengthOutOfRange => {
                        self.error_line(&format!("users: the line could not be read: {errno}"));
                        return None;
                    }
                    Err(_) => format!("it is longer than {LINE_MAX} bytes"),
                };
                self.error_line(&format!("users: the line was not taken: {refused}"));
            }
        }

        fn read_secret(&mut self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
            ask_secret(prompt)
        }
    }

    /// The production `users_admin` syscall channel.
    struct RtChannel;

    impl AdminChannel for RtChannel {
        fn call(&self, req: &[u8], out: &mut [u8]) -> Result<usize, Errno> {
            tairix_rt::users_admin(req, out).map_err(Errno::from_syscall)
        }
    }

    /// A salt drawn from the kernel CSPRNG through the unprivileged
    /// `sys:random` resource; refuses (never guesses) when the draw
    /// fails.
    struct RtSalt;

    impl SaltSource for RtSalt {
        fn salt(&mut self) -> Option<Salt> {
            let fd = tairix_rt::resource_open(b"sys:random", OpenFlags::READ);
            let fd = u32::try_from(fd).ok()?;
            let mut salt = [0u8; SALT_LEN];
            let outcome = tairix_rt::fs_read(fd, 0, &mut salt);
            let _ = tairix_rt::fs_close(fd);
            match outcome {
                Ok(read) if read == SALT_LEN => Some(salt),
                _ => None,
            }
        }
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the
    /// runtime is set up and routes its return value through the `exit`
    /// syscall.
    ///
    /// Exit codes: the session's own code on a normal run (`0` for a clean
    /// exit, or the served short help), `1` on a command line that was not
    /// understood (a malformed argument vector, an unrecognised option, or
    /// an operand).
    fn main() -> i32 {
        let Some(arguments) = tairix_help::arguments("users") else {
            return tairix_help::MISUSE;
        };
        let mut io = RtIo { line: Vec::new() };
        match parse(&arguments) {
            Ok(Command::Session) => {}
            Ok(Command::Help) => return tairix_help::print_own_short_help("users", Some(USAGE)),
            // The non-interactive read: no session, no prompts, just the
            // relayable listing on standard output.
            Ok(Command::List) => return print_listing(&mut io, &RtChannel),
            Err(err) => {
                tairix_help::report_misuse("users", &err);
                return tairix_help::MISUSE;
            }
        }
        run_session(&mut io, &RtChannel, &mut RtSalt, SessionConfig::default())
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program's real
// entry — the freestanding `tairix-rt` `_start` path — is not compiled, so
// this inert `main` keeps the crate building under the host tooling. It
// performs no I/O.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
