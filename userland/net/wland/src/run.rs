//! The `Run` binary of the wireless service, installed at
//! `/System/Services/wland.app/Run` and started by init; an inert stub on the
//! host.
//!
//! One wait set: the wireless rendezvous, the seat's display lease, the
//! machine configuration, the mount table (the store is on the root volume),
//! and for each radio its event port and the replies to the call it has in
//! flight. It parks until one of them, an engine's deadline, a configuration
//! retry or the watchdog's renewal falls due.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;

    use tairix_abi::driver::wlan_channel::{
        wlan_notify_endpoint_for, WLAN_CHANNEL_MAX_REPLY, WLAN_EVENT_MAX,
    };
    use tairix_abi::fs::{FileKind, OpenFlags, RenameFlags};
    use tairix_abi::notice::{Notice, NoticeTopic, WirelessMoves};
    use tairix_abi::seat::DisplayLease;
    use tairix_abi::time::NO_TIMEOUT_NS;
    use tairix_abi::wlan::{WIRELESS_STATE_DIR, WLAN_ENDPOINT, WLAN_MAX_REPLY, WLAN_REQUEST_LEN};
    use tairix_abi::{Errno, WaitSetOp, WaitSourceKind, ORIGIN_WIRE_LEN};
    use tairix_caps::CapabilitySet;
    use tairix_log::{Event, EventId, Field, FieldValue, Level};
    use tairix_procinfo::ConfigFollower;
    use tairix_rt::servicenotice::Watchdog;
    use tairix_rt::{Dir, LogSink, ParentDir, ServedCall};
    use tairix_sysconfig::{SystemConfig, WirelessPolicy};
    use tairix_util::secret::{wipe, WipedBuf};
    use tairix_wland::events::{READY, STORE_DAMAGED};
    use tairix_wland::service::EVENT_PORT_DEPTH;
    use tairix_wland::store::{STORE_MAX, STORE_NAME};
    use tairix_wland::{Io, Watched, Wland};

    const CALL_TOKEN: u64 = 1;
    const LEASE_TOKEN: u64 = 2;
    const CONFIG_TOKEN: u64 = 3;
    const MOUNTS_TOKEN: u64 = 4;
    // A radio's members, by its slot: one byte, so the two bases never meet.
    const REPLY_BASE: u64 = 0x100;
    const EVENT_BASE: u64 = 0x200;

    /// Calls one caller may hold at the rendezvous: a client waits on each
    /// answer before its next. A fail-closed bound.
    const CALLER_DEPTH: usize = 4;

    /// How long a driver has to answer one call; the engine's own deadlines
    /// govern what a late answer means.
    const CALL_DEADLINE_NS: u64 = 4 * tairix_abi::time::NANOS_PER_SEC_U64;

    /// The exit status of a service with no entropy for the handshakes.
    const EXIT_NO_ENTROPY: i32 = 2;

    /// The exit status of a service that cannot serve.
    const EXIT_UNAVAILABLE: i32 = 1;

    /// What marks a damaged store set aside, between the store's name and
    /// the random tag that keeps every one set aside.
    const DAMAGED_MARK: &[u8] = b".damaged.";

    /// Random bytes in a damaged store's tag.
    const DAMAGED_TAG_LEN: usize = 8;

    static LOG: LogSink = LogSink;

    type Service = Wland<LogSink, KernelRng>;

    fn record(id: EventId, level: Level, message: &'static str, fields: &[Field<'_>]) {
        tairix_log::log(
            &LOG,
            &Event {
                level,
                id,
                message,
                fields,
            },
        );
    }

    /// The kernel's generator: every nonce and SAE scalar comes from it.
    struct KernelRng;

    impl tairix_wlan::Rng for KernelRng {
        fn fill(&mut self, out: &mut [u8]) {
            if tairix_rt::random_fill(out).is_err() {
                // A handshake keyed by anything else is no handshake.
                record(
                    tairix_wland::events::DEVICE_FAULT,
                    Level::Error,
                    "wland: the kernel's generator failed; no handshake can be keyed",
                    &[],
                );
                tairix_rt::exit(EXIT_NO_ENTROPY);
            }
        }
    }

    /// The kernel, for the service.
    struct RtIo {
        pid: u64,
    }

    impl Io for RtIo {
        fn open_port(&mut self, slot: u8, endpoint: u64) -> Result<u64, Errno> {
            let port = wlan_notify_endpoint_for(self.pid, u64::from(slot)).ok_or(Errno::NoSpace)?;
            Errno::syscall_result(tairix_rt::port_bind(port, WLAN_EVENT_MAX, EVENT_PORT_DEPTH))?;
            if let Err(errno) = tairix_rt::port_admit(port, endpoint) {
                let _ = tairix_rt::port_unbind(port);
                return Err(errno);
            }
            Ok(port)
        }

        fn close_port(&mut self, port: u64) {
            let _ = tairix_rt::port_unbind(port);
        }

        fn recv_event(&mut self, port: u64, frame: &mut [u8]) -> Result<usize, Errno> {
            let mut sender = [0u8; ORIGIN_WIRE_LEN];
            tairix_rt::ipc_recv(port, frame, &mut sender).map_err(Errno::from_syscall)
        }

        fn post(&mut self, endpoint: u64, request: &[u8]) -> Result<u64, Errno> {
            tairix_rt::call_post(endpoint, request, CALL_DEADLINE_NS).map_err(Errno::from_syscall)
        }

        fn cancel(&mut self, endpoint: u64, ticket: u64) {
            let _ = tairix_rt::call_cancel(endpoint, ticket);
        }

        fn reap(&mut self, endpoint: u64, ticket: u64, reply: &mut [u8]) -> Result<usize, Errno> {
            tairix_rt::call_reap(endpoint, ticket, reply).map_err(Errno::from_syscall)
        }

        fn save(&mut self, document: &[u8]) -> Result<(), Errno> {
            let path = format!("{WIRELESS_STATE_DIR}/{STORE_NAME}");
            tairix_rt::replace_file(&path, document, ParentDir::Existing, 0o600)
        }

        fn set_aside(&mut self) -> Result<(), Errno> {
            let mut tag = [0u8; DAMAGED_TAG_LEN];
            tairix_rt::random_fill(&mut tag)?;
            let mut name = [0u8; STORE_NAME.len() + DAMAGED_MARK.len() + 2 * DAMAGED_TAG_LEN];
            let (stem, hex) = name.split_at_mut(STORE_NAME.len() + DAMAGED_MARK.len());
            let (store, mark) = stem.split_at_mut(STORE_NAME.len());
            store.copy_from_slice(STORE_NAME.as_bytes());
            mark.copy_from_slice(DAMAGED_MARK);
            for (pair, byte) in hex.as_chunks_mut::<2>().0.iter_mut().zip(tag) {
                *pair = tairix_digits::hex::digits(byte);
            }
            let dir = Dir::open(WIRELESS_STATE_DIR.as_bytes()).map_err(Errno::from_syscall)?;
            dir.rename(
                STORE_NAME.as_bytes(),
                &dir,
                &name,
                RenameFlags::NO_REPLACE,
                None,
            )
            .map_err(Errno::from_syscall)
        }
    }

    /// The store as it stands: `Ok(None)` for none yet, an error while the
    /// volume holding it is not there.
    fn read_store() -> Result<Option<WipedBuf>, Errno> {
        let dir = Dir::open(WIRELESS_STATE_DIR.as_bytes()).map_err(Errno::from_syscall)?;
        let file = match dir.open_file(STORE_NAME.as_bytes(), OpenFlags::READ) {
            Ok(file) => file,
            Err(raw) if Errno::from_syscall(raw) == Errno::NotFound => return Ok(None),
            Err(raw) => return Err(Errno::from_syscall(raw)),
        };
        let stat = file.stat().map_err(Errno::from_syscall)?;
        if stat.kind != FileKind::Regular {
            return Err(Errno::OutOfRange);
        }
        // One past the longest document, so an over-long one is read as one
        // and refused by the decoder rather than read short.
        let len = usize::try_from(stat.size)
            .unwrap_or(usize::MAX)
            .min(STORE_MAX + 1);
        let mut buf = WipedBuf::with_capacity(len).map_err(|_| Errno::OutOfMemory)?;
        let into = buf.extend_zeroed(len).ok_or(Errno::OutOfMemory)?;
        let read = file.read_at(0, into).map_err(Errno::from_syscall)?;
        buf.truncate(read);
        Ok(Some(buf))
    }

    /// Read the store into `wland`, while it is still to be read.
    fn load(wland: &mut Service, io: &mut RtIo) {
        if !wland.store_unread() {
            return;
        }
        match read_store() {
            Ok(document) => {
                let _ = wland.load(io, document.as_deref(), tairix_rt::clock_get());
                wland.flush(io);
            }
            // The volume is not there yet; the mount table's move brings it.
            Err(Errno::NotFound | Errno::NotImplemented) => {}
            Err(errno) => record(
                STORE_DAMAGED,
                Level::Warn,
                "wland: the store could not be read; tried again when the volumes move",
                &[Field {
                    key: "error",
                    value: FieldValue::Error(errno),
                }],
            ),
        }
    }

    /// The counts the last instance published, if any: a new one resumes
    /// past them so every reader reads again.
    fn held_moves() -> Option<WirelessMoves> {
        match tairix_rt::notice(NoticeTopic::Wireless) {
            Ok(Notice::Wireless(moves)) => Some(moves),
            _ => None,
        }
    }

    /// The seat's display lease as it stands — a seat nobody holds when it
    /// cannot be read, so nobody is taken to be at the machine.
    fn lease() -> DisplayLease {
        match tairix_rt::notice(NoticeTopic::DisplayLease) {
            Ok(Notice::DisplayLease(lease)) => lease,
            _ => DisplayLease::ended(1, tairix_abi::seat::ReleaseSurface::Handover),
        }
    }

    fn watch(
        set: u64,
        op: WaitSetOp,
        kind: WaitSourceKind,
        id: u64,
        token: u64,
    ) -> Result<(), Errno> {
        Errno::syscall_result(tairix_rt::waitset_ctl(set, op, kind, id, token)).map(|_| ())
    }

    /// The radios' members of the wait set, kept in step with the service:
    /// each radio's slot, control channel and event port.
    #[derive(Default)]
    struct Members {
        held: Vec<(u8, u64, u64)>,
    }

    impl Members {
        /// Bring the members in step with the radios `wland` watches, letting
        /// go a radio whose members cannot be added rather than serving on
        /// blind to it.
        fn sync(&mut self, set: u64, wland: &mut Service, io: &mut RtIo) {
            let watched = |watched: Watched| (watched.slot, watched.endpoint, watched.port);
            if wland.watched().map(watched).eq(self.held.iter().copied()) {
                return;
            }
            let now: Vec<(u8, u64, u64)> = wland.watched().map(watched).collect();
            self.held.retain(|&held| {
                let kept = now.contains(&held);
                if !kept {
                    unwatch(set, held);
                }
                kept
            });
            for member in now {
                if self.held.contains(&member) {
                    continue;
                }
                let (slot, endpoint, port) = member;
                let token = u64::from(slot);
                let added = watch(
                    set,
                    WaitSetOp::Add,
                    WaitSourceKind::CallReply,
                    endpoint,
                    REPLY_BASE + token,
                )
                .and_then(|()| {
                    watch(
                        set,
                        WaitSetOp::Add,
                        WaitSourceKind::Port,
                        port,
                        EVENT_BASE + token,
                    )
                });
                match added {
                    Ok(()) => self.held.push(member),
                    Err(errno) => {
                        unwatch(set, member);
                        wland.lose_radio(io, slot, errno);
                    }
                }
            }
        }
    }

    /// Take a radio's members out of the wait set, whichever of them it holds.
    fn unwatch(set: u64, (slot, endpoint, port): (u8, u64, u64)) {
        let token = u64::from(slot);
        let _ = watch(
            set,
            WaitSetOp::Del,
            WaitSourceKind::CallReply,
            endpoint,
            REPLY_BASE + token,
        );
        let _ = watch(
            set,
            WaitSetOp::Del,
            WaitSourceKind::Port,
            port,
            EVENT_BASE + token,
        );
    }

    /// Bind the rendezvous and the wait set watching it and the notices.
    fn bind() -> Option<u64> {
        let empty = CapabilitySet::empty();
        // Anyone may ask; who may have what is decided per request.
        if tairix_rt::call_create(
            WLAN_ENDPOINT,
            &empty,
            &empty,
            WLAN_REQUEST_LEN,
            WLAN_MAX_REPLY,
            CALLER_DEPTH,
        ) != 0
        {
            return None;
        }
        let set = u64::try_from(tairix_rt::waitset_create()).ok()?;
        let notice = |topic: NoticeTopic, token| {
            watch(
                set,
                WaitSetOp::Add,
                WaitSourceKind::SystemNotice,
                u64::from(topic.as_u32()),
                token,
            )
        };
        watch(set, WaitSetOp::Add, WaitSourceKind::Endpoint, WLAN_ENDPOINT, CALL_TOKEN)
            // Readable only by the holder of the rendezvous just bound.
            .and_then(|()| notice(NoticeTopic::DisplayLease, LEASE_TOKEN))
            .and_then(|()| notice(NoticeTopic::Configuration, CONFIG_TOKEN))
            .and_then(|()| notice(NoticeTopic::Mounts, MOUNTS_TOKEN))
            .ok()
            .map(|()| set)
    }

    /// Answer the call waiting at the rendezvous, erasing what it carried.
    fn serve_call(wland: &mut Service, io: &mut RtIo, request: &mut [u8], reply: &mut [u8]) {
        let Ok(Some(ServedCall { ticket, len })) =
            tairix_rt::call_recv_ready(WLAN_ENDPOINT, request)
        else {
            return;
        };
        let answer = match tairix_rt::peer_origin(WLAN_ENDPOINT, ticket) {
            Ok(caller) => wland.handle(io, &caller, &request[..len], tairix_rt::clock_get(), reply),
            Err(errno) => tairix_abi::reply::write_status_reply(Err(errno), reply),
        };
        wipe(&mut request[..len]);
        let _ = tairix_rt::call_reply(WLAN_ENDPOINT, ticket, &reply[..answer]);
    }

    /// Take every event queued at the port of the radio in `slot`.
    fn serve(
        wland: &mut Service,
        io: &mut RtIo,
        set: u64,
        config: &mut ConfigFollower<WirelessPolicy>,
        watchdog: &mut Watchdog,
    ) -> i32 {
        let mut members = Members::default();
        let mut request = vec![0u8; WLAN_REQUEST_LEN];
        let mut reply = vec![0u8; WLAN_MAX_REPLY];
        let mut call_reply: Vec<u8> = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        let mut published = None;
        loop {
            members.sync(set, wland, io);
            let moves = wland.moves();
            if published != Some(moves) && tairix_rt::notice_publish(&Notice::Wireless(moves)) == 0
            {
                published = Some(moves);
            }
            let now = tairix_rt::clock_get();
            watchdog.renew_if_due(now);
            let timeout = [
                wland.next_deadline().map(|at| at.saturating_sub(now)),
                config.retry_at().map(|at| at.saturating_sub(now)),
                Some(watchdog.timeout_ns(now)),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(NO_TIMEOUT_NS);
            let Ok(woken) = tairix_rt::waitset_wait(set, timeout) else {
                // A dead wait set would make the loop a busy poll.
                record(
                    tairix_wland::events::DEVICE_LOST,
                    Level::Error,
                    "wland: the wait set failed",
                    &[],
                );
                return EXIT_UNAVAILABLE;
            };
            match woken {
                Some(CALL_TOKEN) => serve_call(wland, io, &mut request, &mut reply),
                Some(LEASE_TOKEN) => wland.set_lease(lease()),
                Some(MOUNTS_TOKEN) => load(wland, io),
                Some(token) if (REPLY_BASE..REPLY_BASE + 0x100).contains(&token) => {
                    let slot = u8::try_from(token - REPLY_BASE).unwrap_or(u8::MAX);
                    wland.on_reply_ready(io, slot, &mut call_reply, tairix_rt::clock_get());
                }
                Some(token) if (EVENT_BASE..EVENT_BASE + 0x100).contains(&token) => {
                    let slot = u8::try_from(token - EVENT_BASE).unwrap_or(u8::MAX);
                    wland.on_events_ready(io, slot, tairix_rt::clock_get());
                }
                Some(CONFIG_TOKEN) => apply_config(wland, io, config),
                _ => {
                    let now = tairix_rt::clock_get();
                    if config.retry_at().is_some_and(|at| at <= now) {
                        apply_config(wland, io, config);
                    }
                    wland.on_timer(io, now);
                }
            }
            wland.flush(io);
        }
    }

    /// Read the machine configuration and apply its Wi-Fi policy when it
    /// moved.
    fn apply_config(
        wland: &mut Service,
        io: &mut RtIo,
        config: &mut ConfigFollower<WirelessPolicy>,
    ) {
        let now = tairix_rt::clock_get();
        if let Some(&policy) = config.take(now, tairix_procinfo::config_reading()) {
            wland.set_policy(io, policy, now);
        }
    }

    fn main() -> i32 {
        let Ok(origin) = tairix_rt::self_origin() else {
            return EXIT_UNAVAILABLE;
        };
        let mut io = RtIo { pid: origin.pid() };
        let mut wland = Wland::new(KernelRng, LogSink);
        if let Some(held) = held_moves() {
            wland.resume(held);
        }
        let Some(set) = bind() else {
            record(
                tairix_wland::events::DEVICE_LOST,
                Level::Error,
                "wland: the wireless rendezvous could not be bound",
                &[],
            );
            return EXIT_UNAVAILABLE;
        };
        wland.set_lease(lease());
        let mut config = ConfigFollower::new(|config: &SystemConfig| config.wireless_policy());
        apply_config(&mut wland, &mut io, &mut config);
        load(&mut wland, &mut io);
        record(READY, Level::Info, "wland: serving", &[]);
        let mut watchdog = Watchdog::announce_ready(tairix_rt::clock_get());
        serve(&mut wland, &mut io, set, &mut config, &mut watchdog)
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
