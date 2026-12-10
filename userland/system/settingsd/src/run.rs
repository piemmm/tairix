//! The `Run` binary of the machine-settings service, installed at
//! `/System/Services/settingsd.app/Run` and started by init; an inert stub on
//! the host.
//!
//! It serves `settings-v1` on the reserved rendezvous, parked on a wait set
//! over the rendezvous and the mount table's notice, answering a bounded
//! batch of calls a wake, and publishes the `Configuration` notice whenever
//! what its documents read as moves.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::string::String;
    use alloc::vec::Vec;

    use tairix_abi::driver_store::SystemConfigFile;
    use tairix_abi::origin::Origin;
    use tairix_abi::settings_ipc::{SETTINGS_ENDPOINT, SETTINGS_REPLY_MAX, SETTINGS_REQUEST_MAX};
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{CapabilityId, Errno, NoticeTopic};
    use tairix_caps::CapabilitySet;
    use tairix_log::{Event, EventId, Level};
    use tairix_rt::changenotice::ChangeNotice;
    use tairix_rt::{LogSink, ParentDir, WaitSet};
    use tairix_settingsd::events::{
        CONFIGURATION_UNANNOUNCED, SERVICE_UNAVAILABLE, SETTINGSD_READY,
    };
    use tairix_settingsd::{document_ceiling, DocumentStore, Rendezvous, SettingsService, Waiting};

    /// Calls one caller may hold at the rendezvous. An administrator's tools
    /// ask one at a time; a fail-closed bound, past which the kernel refuses
    /// that caller's post.
    const CALLER_DEPTH: usize = 8;

    const TOKEN_CALL: u64 = 1;
    const TOKEN_MOUNTS: u64 = 2;

    fn record(id: EventId, level: Level, message: &str) {
        tairix_log::log(
            &LogSink,
            &Event {
                level,
                id,
                message,
                fields: &[],
            },
        );
    }

    /// The two layers of each document, through the VFS under the service's
    /// own identity.
    struct VfsStore;

    /// The settings rendezvous, through the kernel.
    struct KernelRendezvous;

    impl Rendezvous for KernelRendezvous {
        fn next(&mut self, request: &mut [u8]) -> Result<Option<Waiting>, Errno> {
            tairix_rt::call_recv_ready(SETTINGS_ENDPOINT, request).map(|call| {
                call.map(|call| Waiting {
                    ticket: call.ticket,
                    len: call.len,
                })
            })
        }

        fn origin(&self, ticket: u64) -> Result<Origin, Errno> {
            tairix_rt::peer_origin(SETTINGS_ENDPOINT, ticket)
        }

        fn answer(&mut self, ticket: u64, reply: &[u8]) {
            // An answer the caller is gone for changes nothing served.
            let _ = tairix_rt::call_reply(SETTINGS_ENDPOINT, ticket, reply);
        }
    }

    /// The announcements that the documents moved, counted on.
    struct Announcer {
        notice: ChangeNotice,
        next: u64,
    }

    impl Announcer {
        fn resume() -> Self {
            let (notice, next) = ChangeNotice::resume(NoticeTopic::Configuration);
            Self { notice, next }
        }

        /// Tell every follower of the documents that they moved, if they did.
        fn announce_moves(&mut self, service: &mut SettingsService<VfsStore, LogSink>) {
            if !service.moved() {
                return;
            }
            if self.notice.announce(self.next).is_err() {
                record(
                    CONFIGURATION_UNANNOUNCED,
                    Level::Warn,
                    "settingsd: the kernel refused to announce that the configuration moved",
                );
            }
            self.next = self.next.wrapping_add(1);
        }
    }

    impl DocumentStore for VfsStore {
        fn read(&mut self, which: SystemConfigFile) -> Result<Option<String>, Errno> {
            which.read_effective(|path| {
                tairix_rt::read_document(path.as_bytes(), document_ceiling(which))
            })
        }

        fn replace(&mut self, which: SystemConfigFile, text: &str) -> Result<(), Errno> {
            // The image lays out the service's directories; it may not make one.
            tairix_rt::replace_file(
                which.path(),
                text.as_bytes(),
                ParentDir::Existing,
                tairix_abi::fs::FS_NEW_FILE_MODE,
            )
        }
    }

    /// Bind the rendezvous, admitting only a holder of `CAP_SETTINGS_WRITE`.
    fn bind() -> bool {
        let mut send = CapabilitySet::empty();
        send.insert(CapabilityId::SETTINGS_WRITE);
        tairix_rt::call_create(
            SETTINGS_ENDPOINT,
            &send,
            &CapabilitySet::empty(),
            SETTINGS_REQUEST_MAX,
            SETTINGS_REPLY_MAX,
            CALLER_DEPTH,
        ) == 0
    }

    /// A zeroed buffer of `len` bytes, or `None` when the heap cannot hold it.
    fn buffer(len: usize) -> Option<Vec<u8>> {
        tairix_util::fallible::filled(len, 0)
    }

    /// Serve calls until the rendezvous fails, returning the exit code. The
    /// mount table's notice is followed too: the volume holding the
    /// administrator's layer arriving moves what the documents hold with no
    /// call made.
    fn serve(service: &mut SettingsService<VfsStore, LogSink>) -> i32 {
        let (Some(mut request), Some(mut reply)) =
            (buffer(SETTINGS_REQUEST_MAX), buffer(SETTINGS_REPLY_MAX))
        else {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "settingsd: no memory for a request",
            );
            return 1;
        };
        let mounts = u64::from(NoticeTopic::Mounts.as_u32());
        let Ok(set) = WaitSet::create() else {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "settingsd: no wait set could be made",
            );
            return 1;
        };
        if set
            .add(WaitSourceKind::Endpoint, SETTINGS_ENDPOINT, TOKEN_CALL)
            .is_err()
            || set
                .add(WaitSourceKind::SystemNotice, mounts, TOKEN_MOUNTS)
                .is_err()
        {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "settingsd: the rendezvous and the mount table cannot be watched",
            );
            return 1;
        }
        let mut announcer = Announcer::resume();
        announcer.announce_moves(service);
        let mut following_mounts = true;
        loop {
            // Once every document is readable only a write of this service's
            // own moves them, so the mount table is followed no further.
            if following_mounts && !service.awaits_a_volume() {
                following_mounts = false;
                let _ = tairix_rt::waitset_ctl(
                    set.handle(),
                    WaitSetOp::Del,
                    WaitSourceKind::SystemNotice,
                    mounts,
                    TOKEN_MOUNTS,
                );
            }
            let mut token = 0;
            if tairix_rt::waitset_wait(set.handle(), u64::MAX, &mut token) != 0 {
                // A dead wait set would degrade the loop into a busy poll.
                record(
                    SERVICE_UNAVAILABLE,
                    Level::Warn,
                    "settingsd: the wait set failed",
                );
                return 1;
            }
            if token == TOKEN_CALL
                && !service.answer_calls(&mut KernelRendezvous, &mut request, &mut reply)
            {
                return 1;
            }
            if token == TOKEN_MOUNTS || service.written() {
                announcer.announce_moves(service);
            }
        }
    }

    fn main() -> i32 {
        if !bind() {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "settingsd: cannot bind the settings rendezvous",
            );
            return 1;
        }
        record(SETTINGSD_READY, Level::Info, "settingsd: serving settings");
        if tairix_rt::servicenotice::announce_ready().is_err() {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "settingsd: the service manager did not record this readiness",
            );
        }
        serve(&mut SettingsService::new(VfsStore, LogSink))
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
