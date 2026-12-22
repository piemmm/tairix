//! The `Run` entry-point binary of `wifi`.
//!
//! A pure-Rust program over `tairix-rt`. It reaches the wireless service over
//! its transport, waits on the wireless notice armed before anything is read,
//! asks a passphrase on its terminal, and binds only to its inherited
//! descriptors.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    use tairix_abi::account::MAX_PASSWORD_LEN;
    use tairix_abi::notice::NoticeTopic;
    use tairix_abi::waitset::WaitSourceKind;
    use tairix_abi::wlan::PASSPHRASE_MAX;
    use tairix_abi::Errno;
    use tairix_help::BundleHelp;
    use tairix_rt::io::{write_stderr_line, Stdout};
    use tairix_rt::WaitSet;
    use tairix_util::secret::{SecretFileRefusal, SecretRefusal, WipedBuf};
    use tairix_wifi::{parse, run, Notices, Seams, Secrets, OWN_WORD, PASSPHRASE_FILE_MAX};
    use tairix_wlanclient::{Client, RtTransport};

    // The terminal prompt reads a password's bound: it must take any
    // passphrase a join carries.
    const _: () = assert!(MAX_PASSWORD_LEN >= PASSPHRASE_MAX);

    /// The wireless notice on a wait-set of its own, or why there is none,
    /// which only a command that waits is told.
    struct RtNotices(Result<WaitSet, Errno>);

    impl RtNotices {
        fn arm() -> Self {
            Self(WaitSet::create().and_then(|set| {
                set.add(
                    WaitSourceKind::SystemNotice,
                    u64::from(NoticeTopic::Wireless.as_u32()),
                    0,
                )
                .map(|()| set)
            }))
        }
    }

    impl Notices for RtNotices {
        fn now(&self) -> u64 {
            tairix_rt::clock_get()
        }

        fn wait(&mut self, deadline_ns: u64) -> Result<(), Errno> {
            match &self.0 {
                Ok(set) => set.wait_until(deadline_ns).map(drop),
                Err(errno) => Err(*errno),
            }
        }
    }

    /// The terminal the program was started on, and its files.
    struct RtSecrets;

    impl Secrets for RtSecrets {
        fn ask(&mut self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
            tairix_rt::io::ask_secret(prompt)
        }

        fn file(&mut self, path: &str) -> Result<WipedBuf, SecretFileRefusal> {
            tairix_rt::read_secret_file(path, PASSPHRASE_FILE_MAX)
        }
    }

    /// Program entry point.
    ///
    /// Exit codes: `0` when the command completed, `1` when it was refused,
    /// failed, or was not understood, with the reason on standard error.
    fn main() -> i32 {
        let Some(arguments) = tairix_help::arguments(OWN_WORD) else {
            return tairix_help::MISUSE;
        };
        let command = match parse(&arguments) {
            Ok(command) => command,
            Err(err) => {
                tairix_help::report_misuse(OWN_WORD, &err);
                return tairix_help::MISUSE;
            }
        };
        // Armed before anything is read, so no change the service makes after
        // a command reads its starting point is missed.
        let mut notices = RtNotices::arm();
        let locale = tairix_help::user_locale();
        let mut seams = Seams {
            client: &mut Client::new(RtTransport),
            notices: &mut notices,
            secrets: &mut RtSecrets,
            help: &BundleHelp::new(OWN_WORD),
            out: &Stdout,
        };
        match run(command, locale, &mut seams) {
            Ok(()) => 0,
            Err(err) => {
                write_stderr_line(format_args!("{OWN_WORD}: {err}"));
                1
            }
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
