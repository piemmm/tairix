//! The `Run` entry-point binary of the `smbtree` tool.
//!
//! `main` parses the argument vector and runs the parsed command against the
//! production seams: a `tairix_discovery::RtDiscovery` session, opened only
//! when hosts are looked for and parked on its doorbell between answers; the
//! network-share service through `tairix_netshare`; the account directory; the
//! bundle's own help; and the inherited standard streams.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    use tairix_abi::discovery_ipc::{Entry, Query};
    use tairix_abi::netshare_ipc::{Connect, Shares};
    use tairix_discovery::walk::Directory;
    use tairix_discovery::{DiscoveryError, RtDiscovery, Waited};
    use tairix_help::BundleHelp;
    use tairix_netshare::{Client, Error as ShareError, RtSignIn, RtTransport};
    use tairix_rt::io::{write_stderr_line, Stderr, Stdout};
    use tairix_smbtree::{parse, run, Browser, Lister};

    /// The discovery service, reached lazily: a share listing needs no
    /// session.
    struct RtBrowser(Option<RtDiscovery>);

    impl RtBrowser {
        fn discovery(&mut self) -> Result<&mut RtDiscovery, DiscoveryError> {
            match &mut self.0 {
                Some(discovery) => Ok(discovery),
                none => Ok(none.insert(RtDiscovery::open()?)),
            }
        }
    }

    impl Directory for RtBrowser {
        fn start(&mut self, query: &Query<'_>) -> Result<u32, DiscoveryError> {
            self.discovery()?.session().start(query)
        }

        fn stop(&mut self, request: u32) -> Result<(), DiscoveryError> {
            self.discovery()?.session().stop(request)
        }
    }

    impl Browser for RtBrowser {
        fn wait(
            &mut self,
            until: u64,
            each: &mut dyn FnMut(&Entry<'_>),
        ) -> Result<Waited, DiscoveryError> {
            self.discovery()?.wait(Some(until), each)
        }

        fn now(&self) -> u64 {
            tairix_rt::clock_get()
        }
    }

    /// The network-share service, one client for every host so its reply
    /// buffer is had once.
    struct RtLister(Client<RtTransport>);

    impl Lister for RtLister {
        fn shares(
            &mut self,
            connect: Connect<'_>,
            special: bool,
        ) -> Result<Shares<'_>, ShareError> {
            self.0.shares(connect, special)
        }
    }

    /// Program entry point. Exit codes: `0` when the listing was written or
    /// the help was, `1` when the command line was not understood, the
    /// network could not be browsed, or a host's shares could not be listed,
    /// and `2` on an output failure.
    fn main() -> i32 {
        let Some(arguments) = tairix_help::arguments("smbtree") else {
            return tairix_help::MISUSE;
        };
        let command = match parse(&arguments) {
            Ok(command) => command,
            Err(err) => {
                tairix_help::report_misuse("smbtree", &err);
                return tairix_help::MISUSE;
            }
        };
        let help = BundleHelp::new("smbtree");
        match run(
            command,
            tairix_help::user_locale(),
            &mut RtBrowser(None),
            &mut RtLister(Client::new(RtTransport)),
            &RtSignIn,
            &help,
            &Stdout,
            &Stderr,
        ) {
            Ok(status) => status,
            Err(err) => {
                if err.misused() {
                    tairix_help::report_misuse("smbtree", &err);
                } else {
                    write_stderr_line(format_args!("smbtree: {err}"));
                }
                err.status()
            }
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
