//! The `Run` entry-point binary of the journal service — the long-running
//! user-space service that owns authoritative system-log segment writes
//! (`plans/SYSLOG.md` §12/§15). `init` does not launch it yet.
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the Rust
//! userland runtime `tairix-rt` — never the C ABI, which exists solely for
//! programs *not* written in Rust. `tairix-rt` provides `_start`, the
//! per-process stack canary, the panic handler, the `#[global_allocator]`, and
//! the syscall wrappers (`call_create`/`call_recv`/`call_reply`/
//! `call_peer_origin`/`self_origin`/`boot_id`/`clock_get`/`wall_time`/the
//! `fs_*` file API); `tairix_rt::entry!` names this program's `main`.
//!
//! # What this service does
//!
//! At startup it reads its installation identity — the per-installation
//! machine-id (`/System/Security/MachineId`, non-secret) and, when present,
//! the log-attestation key (`/System/Security/Keys/LogAttestation`, the secret
//! that seals `audit`/`security` segments) — reads its own attested `Origin`
//! (`self_origin`) and the per-boot `BootId`, and builds a `Journal` over an
//! FS-backed `SegmentStore` that writes each closed segment as its own
//! immutable file under `/System/Logs/<stream>/`. It then binds the well-known
//! `LOG_INGRESS_ENDPOINT` (an unrestricted-sender call endpoint — any process
//! may post a log record, but the id is a reserved rendezvous the kernel binds
//! only for the `journald` account holding `CAP_IPC_BIND_PRIVILEGED`: a
//! squatter could otherwise capture every process's log traffic) and blocks in
//! a serve loop: receive a framed
//! request, read the caller's kernel-attested `Origin` (`call_peer_origin`,
//! never a caller claim), stamp the record with the journal's own ingest lane
//! and the current monotonic + wall time, and hand it to the `serve` dispatch
//! core (`tairix_journald::serve`), which admits it under the attested origin
//! and commits it. It installs a per-stream rate limit so a log flood on the
//! caller-writable `runtime`/`debug` streams is bounded (the system-authority
//! streams are never dropped); dropped records surface as coalesced trusted
//! loss records on the `journal` stream.
//!
//! Every authoritative fact — origin, source, stream, sequence, time — is the
//! kernel's or the journal's, never the caller's; the caller supplies only its
//! message and advisory hints. Missing installation identity fails closed
//! (`audit`/`security` cannot be sealed without the key, and the service
//! refuses to start without a machine-id or boot-id rather than binding logs
//! to a fabricated genesis).
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
// Compiled only for the freestanding service binary, which links the optional
// `tairix-rt` runtime through the default `program` feature. The kernel and
// host tooling build only this crate's *library*, so this module (and
// `tairix-rt`) never enter those builds.
#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::vec;
    use alloc::vec::Vec;

    use tairix_abi::log_ingress::{
        encode_reply, LOG_INGRESS_ENDPOINT, LOG_INGRESS_MAX_REQUEST, LOG_INGRESS_REPLY_LEN,
    };
    use tairix_abi::sysinfo::MACHINE_ID_PATH;
    use tairix_abi::time::{Duration64, WallClockReading};
    use tairix_abi::{Errno, MACHINE_ID_LEN};
    use tairix_caps::CapabilitySet;
    use tairix_journald::store::{
        next_segment_id, segment_placement_for, stream_directory, LOG_ATTESTATION_KEY_PATH,
    };
    use tairix_journald::{serve, Clock, Ingest};
    use tairix_log::{
        machine_id_hash, Journal, LogAttestationKey, RateLimit, RateLimiter, SegmentStore, Stream,
        LOG_ATTESTATION_KEY_FILE_LEN, MAX_RECORD_PAYLOAD, SEGMENT_BUF_BYTES, STREAM_COUNT,
    };
    use tairix_rt::io::write_stderr_line;

    /// Records one client may have queued at the ingress endpoint and not yet
    /// serviced (a fail-closed memory bound, paid by that client).
    const CALLER_DEPTH: usize = 16;

    /// The journal's own ingest-lane CPU identity for the records it stamps at
    /// the user-space IPC boundary (records arriving over IPC have no
    /// originating CPU of their own — SYSLOG §5.2). A single serving task, so a
    /// single lane.
    const INGEST_CPU: u32 = 0;

    /// Sustained records per second admitted on the `runtime` stream before
    /// dropping, with the burst that may arrive back-to-back. These bound a
    /// log-driven denial of service (the SYSLOG loss/rate-limit contract); they
    /// are a fixed security budget, not a hardware-scaled capacity, sized to
    /// absorb normal service chatter and a reasonable burst while capping a
    /// runaway emitter.
    const RUNTIME_RATE_PER_SEC: u32 = 2_000;
    const RUNTIME_BURST: u32 = 512;

    /// The same budget for the high-volume `debug` stream — a higher sustained
    /// rate and burst, since diagnostic logs are chattier and short-lived.
    const DEBUG_RATE_PER_SEC: u32 = 8_000;
    const DEBUG_BURST: u32 = 2_048;

    /// Minimum spacing between coalesced rate-limit loss records for a stream,
    /// so a sustained flood yields at most one loss record per interval rather
    /// than a second flood of loss records.
    const RATE_LOSS_REPORT_SECS: i64 = 5;

    /// Read the whole of a fixed-size identity/key file at `path` into `buf`,
    /// returning `Ok(())` only when exactly `buf.len()` bytes were read. A
    /// missing file, a short read, or any I/O error fails closed.
    fn read_exact_file(path: &str, buf: &mut [u8]) -> Result<(), i64> {
        let file = tairix_rt::open(path.as_bytes())?;
        let read = file.read_at(0, buf)?;
        if read == buf.len() {
            Ok(())
        } else {
            Err(Errno::BufferTooSmall.to_syscall())
        }
    }

    /// The production [`SegmentStore`]: it writes each closed, immutable
    /// segment as its own file under `/System/Logs/<stream>/`, deriving the
    /// placement from the segment's own header (never a caller claim). It
    /// creates the per-stream directory on first use (an already-existing
    /// directory is not an error), creates the segment's file exclusively so
    /// no segment is ever overwritten, and syncs it so a power loss cannot
    /// lose an acknowledged segment.
    struct FsSegmentStore;

    impl SegmentStore for FsSegmentStore {
        type Error = Errno;

        fn store_segment(&mut self, bytes: &[u8]) -> Result<(), Errno> {
            // Placement is read from the segment's self-checksummed header, so
            // a corrupt image fails closed rather than landing at a guessed
            // path.
            let (dir, path) = segment_placement_for(bytes).map_err(|_| Errno::OutOfRange)?;

            // Ensure the per-stream directory exists. An `AlreadyExists`
            // return is the steady-state case and is not an error; any other
            // failure is surfaced.
            let mkdir = tairix_rt::fs_mkdir(dir.as_bytes(), tairix_abi::fs::FS_NEW_DIR_MODE);
            if mkdir < 0 {
                let err = Errno::from_syscall(mkdir);
                if err != Errno::AlreadyExists {
                    return Err(err);
                }
            }

            let file = tairix_rt::create_new(path.as_bytes(), tairix_abi::fs::FS_NEW_FILE_MODE)
                .map_err(Errno::from_syscall)?;
            let written = file.write_at(0, bytes).map_err(Errno::from_syscall)?;
            if written != bytes.len() {
                return Err(Errno::NoSpace);
            }
            // Flush so an acknowledged segment survives a power loss.
            let synced = tairix_rt::fs_sync(file.fd());
            if synced < 0 {
                return Err(Errno::from_syscall(synced));
            }
            Ok(())
        }
    }

    /// Read the per-request clock: the mandatory monotonic ordering time and
    /// the wall-clock reading with its trust state. A wall clock that is not
    /// yet set reads as the epoch tagged `Unset`; a failure to read it at all
    /// degrades to `Unset` rather than dropping the record (the monotonic
    /// clock is the ordering authority, never the wall clock — SYSLOG §5.1).
    fn read_clock() -> Clock {
        let monotonic = Duration64::from_nanos(tairix_rt::clock_get());
        let wall = tairix_rt::wall_time().unwrap_or(WallClockReading::UNSET);
        Clock { monotonic, wall }
    }

    /// Answer `ticket` with a framed status reply. A failure to even frame the
    /// reply is dropped: the client's `ipc_call` then observes a truncated
    /// reply and fails closed on decode.
    fn reply(reply_buf: &mut [u8], ticket: u64, result: Result<(), Errno>) {
        if let Ok(total) = encode_reply(result, reply_buf) {
            let _ = tairix_rt::call_reply(LOG_INGRESS_ENDPOINT, ticket, &reply_buf[..total]);
        }
    }

    /// The id each stream's next segment takes: one past the highest its
    /// directory already holds, so a restart neither reuses nor overwrites a
    /// segment an earlier run wrote. A stream with no directory yet starts at
    /// zero.
    fn next_segment_ids() -> Result<[u64; STREAM_COUNT], Errno> {
        let mut next = [0u64; STREAM_COUNT];
        for stream in Stream::ALL {
            let id = match tairix_rt::read_dir_all(stream_directory(stream).as_bytes()) {
                Ok(listing) => next_segment_id(&listing)?,
                Err(raw) if Errno::from_syscall(raw) == Errno::NotFound => 0,
                Err(raw) => return Err(Errno::from_syscall(raw)),
            };
            next[stream.as_u8() as usize] = id;
        }
        Ok(next)
    }

    /// State why the service cannot start, and end it.
    fn refuse(reason: &str, status: i32) -> i32 {
        write_stderr_line(reason);
        status
    }

    /// Bind the ingress endpoint and serve log records for the life of the
    /// service.
    fn main() -> i32 {
        // Load the installation identity. The machine-id binds the log
        // genesis to this installation and is mandatory; a system without one
        // is unprovisioned and the service fails closed rather than binding
        // its logs to a fabricated genesis.
        let mut machine_id = [0u8; MACHINE_ID_LEN];
        if read_exact_file(MACHINE_ID_PATH, &mut machine_id).is_err() {
            return refuse("journald: no machine id; the system is unprovisioned", 2);
        }
        let machine_hash = machine_id_hash(&machine_id);

        // The per-boot id likewise binds the genesis; it is minted early in
        // boot, so a failure here means the random subsystem never seeded and
        // the service fails closed (PID 1 relaunches).
        let Ok(boot_id) = tairix_rt::boot_id() else {
            return refuse("journald: no boot id", 3);
        };

        // The journal's own attested origin, for the trusted records it authors
        // itself (the `security` spoof-notes). Read from the kernel, never
        // self-claimed.
        let Ok(own_origin) = tairix_rt::self_origin() else {
            return refuse("journald: no attested origin", 4);
        };

        let Ok(next_ids) = next_segment_ids() else {
            return refuse(
                "journald: cannot list the stored segments to number the next",
                5,
            );
        };

        // The log-attestation key seals `audit`/`security` segments. It is
        // optional: without it those two streams fail closed at rotation (no
        // unsigned audit segment is ever written), while `boot`/`runtime`/
        // `debug`/`journal` are served normally. A malformed key file is
        // treated as absent rather than trusted.
        let mut key_bytes = [0u8; LOG_ATTESTATION_KEY_FILE_LEN];
        let seal_key: Option<LogAttestationKey> =
            if read_exact_file(LOG_ATTESTATION_KEY_PATH, &mut key_bytes).is_ok() {
                LogAttestationKey::from_file_bytes(&key_bytes).ok()
            } else {
                None
            };

        // One working buffer per stream, held for the life of the journal.
        let mut buffers: [Vec<u8>; STREAM_COUNT] =
            core::array::from_fn(|_| vec![0u8; SEGMENT_BUF_BYTES]);
        let [b0, b1, b2, b3, b4, b5] = &mut buffers;
        let bufs: [&mut [u8]; STREAM_COUNT] = [
            b0.as_mut_slice(),
            b1.as_mut_slice(),
            b2.as_mut_slice(),
            b3.as_mut_slice(),
            b4.as_mut_slice(),
            b5.as_mut_slice(),
        ];

        // Install the ingress rate limit so a log flood on the caller-writable
        // `runtime`/`debug` streams is bounded; the four system-authority
        // streams are never dropped, and dropped records surface as coalesced
        // trusted loss records.
        let limiter = RateLimiter::new(
            RateLimit::per_second(RUNTIME_RATE_PER_SEC, RUNTIME_BURST),
            RateLimit::per_second(DEBUG_RATE_PER_SEC, DEBUG_BURST),
            Duration64::from_secs(RATE_LOSS_REPORT_SECS),
        );
        let mut journal = Journal::new(
            FsSegmentStore,
            machine_hash,
            boot_id,
            seal_key,
            own_origin,
            bufs,
        )
        .with_rate_limit(limiter)
        .continuing_segments(next_ids);
        let mut ingest = Ingest::new(INGEST_CPU);

        // Publish the endpoint. Unrestricted-sender (empty `send_caps`): any
        // process may post a log record. `recv_caps` is empty — endpoint
        // ownership already restricts receive to this task.
        let empty = CapabilitySet::empty();
        let bound = tairix_rt::call_create(
            LOG_INGRESS_ENDPOINT,
            &empty,
            &empty,
            LOG_INGRESS_MAX_REQUEST,
            LOG_INGRESS_REPLY_LEN,
            CALLER_DEPTH,
        );
        if bound != 0 {
            // Could not publish (already bound, or no registry): fail closed;
            // PID 1 supervises and relaunches.
            return refuse("journald: cannot bind the log ingress endpoint", 1);
        }

        let mut request = vec![0u8; LOG_INGRESS_MAX_REQUEST];
        let mut scratch = vec![0u8; MAX_RECORD_PAYLOAD];
        let mut reply_buf = [0u8; LOG_INGRESS_REPLY_LEN];
        loop {
            let mut ticket: u64 = 0;
            // A transient recv error (e.g. an oversize request left queued)
            // must not kill the server; drop it and continue.
            let Ok(request_len) =
                tairix_rt::call_recv(LOG_INGRESS_ENDPOINT, &mut request, &mut ticket)
            else {
                continue;
            };

            // Attest the caller. A failure to read the peer origin is
            // fail-closed: reply an error rather than admitting an unattested
            // record.
            let caller = match tairix_rt::peer_origin(LOG_INGRESS_ENDPOINT, ticket) {
                Ok(origin) => origin,
                Err(err) => {
                    reply(&mut reply_buf, ticket, Err(err));
                    continue;
                }
            };

            let clock = read_clock();
            let result = serve(
                &mut journal,
                &caller,
                &mut ingest,
                clock,
                &request[..request_len],
                &mut scratch,
            );
            reply(&mut reply_buf, ticket, result);
        }
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// Whenever the real freestanding `tairix-rt` `_start` path is not compiled —
// on the host (`cargo build --workspace`, clippy, fmt), or for a
// `program`-less build of this crate — this inert `main` keeps the crate
// building under the host tooling. It performs no I/O.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
