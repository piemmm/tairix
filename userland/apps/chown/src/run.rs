//! The `Run` binary of the `chown` tool.
//!
//! `main` runs the parsed command against the production seams:
//! `tairix_rt::copy::WorkingDirectory`, through whose descriptors every
//! operand is opened and every tree walked, the kernel deciding each change;
//! `RtAccounts`, the ungated account and group directories; the bundle's own
//! `Help/` tree; and the inherited standard streams. On the host it is an
//! inert stub, so the workspace build, clippy and fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::string::String;
    use tairix_abi::Errno;
    use tairix_chown::{parse, run, Account, Accounts};
    use tairix_help::BundleHelp;
    use tairix_procinfo::{
        first_group, first_user, group_named, user_named, IpcTransport, ListError,
    };
    use tairix_rt::copy::WorkingDirectory;
    use tairix_rt::io::{write_stderr_line, Stderr, Stdout};

    /// The production [`Accounts`]: the ungated `USER_DIRECTORY` and
    /// `GROUP_DIRECTORY` queries `stat` and `whoami` read. A name listed twice
    /// answers with its first entry, so the answer does not hang on the
    /// service's order.
    struct RtAccounts;

    impl Accounts for RtAccounts {
        fn user(&self, name: &str) -> Result<Option<Account>, Errno> {
            let record = user_named(&IpcTransport, name).map_err(ListError::errno)?;
            Ok(record.map(|record| Account {
                uid: record.uid,
                login_group: record.primary_gid,
            }))
        }

        fn group(&self, name: &str) -> Result<Option<u32>, Errno> {
            let record = group_named(&IpcTransport, name).map_err(ListError::errno)?;
            Ok(record.map(|record| record.gid))
        }

        fn user_name(&self, uid: u32) -> Result<Option<String>, Errno> {
            first_user(&IpcTransport, |record| {
                (record.uid == uid).then(|| name_of(record.name_bytes()))
            })
            .map(Option::flatten)
            .map_err(ListError::errno)
        }

        fn group_name(&self, gid: u32) -> Result<Option<String>, Errno> {
            first_group(&IpcTransport, |record| {
                (record.gid == gid).then(|| name_of(record.name_bytes()))
            })
            .map(Option::flatten)
            .map_err(ListError::errno)
        }
    }

    /// A listed name as text; one that is not UTF-8 is reported by number.
    fn name_of(bytes: &[u8]) -> Option<String> {
        core::str::from_utf8(bytes).ok().map(String::from)
    }

    /// Program entry point, which `tairix-rt`'s `_start` calls and whose
    /// value it exits with: `0` when every change succeeded, `1` otherwise or
    /// for a command line not understood, as GNU's `chown` ends.
    fn main() -> i32 {
        let Some(arguments) = tairix_help::arguments("chown") else {
            return tairix_help::MISUSE;
        };
        let command = match parse(&arguments) {
            Ok(command) => command,
            Err(err) => {
                tairix_help::report_misuse("chown", &err);
                return tairix_help::MISUSE;
            }
        };
        match run(
            command,
            tairix_help::user_locale(),
            &WorkingDirectory,
            &RtAccounts,
            &BundleHelp::new("chown"),
            &Stdout,
            &Stderr,
        ) {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(err) => {
                write_stderr_line(format_args!("chown: {err}"));
                1
            }
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
