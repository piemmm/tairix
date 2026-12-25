//! The `Run` entry-point binary of the `memsoak` memory-stability fixture —
//! the program the aarch64 memory-stability QEMU vertical runs from the
//! scripted root shell (`plans/APPS.md` "Immediate work" I2/I3).
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the Rust
//! userland runtime `tairix-rt` — never the C ABI, which exists solely for
//! programs *not* written in Rust. `tairix-rt` provides `_start`, the
//! per-process stack canary, the panic handler, the `mem_map`-backed global
//! allocator, and the syscall wrappers; `tairix_rt::entry!` names this
//! program's `main`.
//!
//! `main` soaks the kernel's per-cycle memory behaviour on the live system:
//!
//! 1. **Warmup** — `WARMUP_CYCLES` full cycles, paying every once-per-boot
//!    cost (the app store's verification cache admitting `true.app`,
//!    sysinfod's heap reaching its query working set) off the measured
//!    window.
//! 2. **Baseline** — one `KERNEL_MEMORY_STATS` query through the System
//!    Information API (`sysinfod` gates it on this process's own
//!    `CAP_SYSINFO_KERNEL`, kernel-attested — no ambient authority),
//!    reduced to the sampled quantity by `tairix_test_memsoak::sample_bytes`.
//! 3. **Soak** — `MEASURED_CYCLES` cycles, each the I2 login/logout
//!    equivalent plus the I3 `top -d0` refresh shape: spawn and reap a
//!    `true.app` child off the mounted store (the full spawn → exit → reap →
//!    teardown path, including user-frame and page-table reclamation), a
//!    timed `stream_read` whose bound elapses (the refresh park), a
//!    self-scoped process-list walk, and a memory query round trip over the
//!    live `sysinfod` IPC endpoint.
//! 4. **Verdict** — one more sample; the strict comparison lives in the
//!    host-tested library (`lib.rs`).
//! 5. **Squeeze** — read programs until the kernel caches a good deal of them,
//!    then reserve all that is free and half of that besides, which the kernel
//!    must take back for it, and ask for the whole machine, which must be
//!    refused with the caches left standing.
//!
//! On a stable soak and a met request it prints the `MEMSOAK PASS …` line and
//! exits `0`; the consuming vertical's script keys its PASS chain on that
//! marker.
//!
//! **A failed soak never exits.** The vertical's guest-side sink arms its
//! PASS chain on this program's audited `exit`, so the failure path prints
//! the `MEMSOAK FAIL …` line (or the failing step's reason) to standard
//! error and parks forever off the run queue — the run then times out and
//! the harness reports the failure loudly, with the diagnosis in the serial
//! transcript (fail loud, and no CPU is burned while failing).
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;

    use tairix_abi::fs::DirEntries;
    use tairix_abi::sysinfo::{KernelMemoryStats, SysinfoQueryId};
    use tairix_abi::{Errno, MapFlags};
    use tairix_procinfo::{
        call, for_each_cache_ledger, for_each_process, memory_pressure, IpcTransport, Transport,
        WalkStep,
    };
    use tairix_rt::io::{write_stderr_line, Stdin, Stdout, Write};
    use tairix_test_memsoak::{
        partitions, reclaimable_bytes, report_line, requests, sample_bytes, verdict, Verdict,
        CACHED_BYTES, CACHED_STORE, CHILD_PATH, CYCLE_PARK_NANOS, MEASURED_CYCLES, WARMUP_CYCLES,
    };

    /// Take one soak sample through the System Information API: one
    /// `KERNEL_MEMORY_STATS` round trip, decoded through the frozen
    /// `sysinfo-v1` wire type and reduced by `sample_bytes` (which documents
    /// why free memory alone is not the quantity to judge). Fails closed on
    /// a refusal or a malformed reply — the soak never fabricates a sample.
    ///
    /// The record's per-class figures must partition the RAM they describe
    /// before any of it is judged: a live kernel whose own books do not
    /// balance is a defect the soak reports rather than measures against.
    fn sample(transport: &dyn Transport) -> Result<u64, &'static str> {
        let bytes = call(transport, SysinfoQueryId::KERNEL_MEMORY_STATS, &[])
            .map_err(|_| "memsoak: KERNEL_MEMORY_STATS query refused")?;
        let stats = KernelMemoryStats::from_bytes(&bytes)
            .map_err(|_| "memsoak: KERNEL_MEMORY_STATS reply malformed")?;
        if !partitions(&stats) {
            return Err("memsoak: kernel memory classes do not partition the RAM");
        }
        Ok(sample_bytes(&stats))
    }

    /// One soak cycle: spawn and reap a `true.app` child (the full
    /// teardown path), park on a timed read whose bound elapses (the
    /// `top -d0` refresh shape — the elapsed bound is the expected outcome,
    /// not an error), then walk the self-scoped process list. Any step that
    /// refuses outright fails the cycle with its reason.
    fn cycle(transport: &dyn Transport) -> Result<(), &'static str> {
        let pid = tairix_rt::spawn(CHILD_PATH);
        if pid < 0 {
            return Err("memsoak: child spawn refused");
        }
        let mut status = 0i32;
        if tairix_rt::wait_exit(pid, &mut status) < 0 {
            return Err("memsoak: child wait refused");
        }
        if status != 0 {
            return Err("memsoak: child exited non-zero");
        }
        // The timed park: the bound elapsing with no input is the expected
        // outcome (nobody types during the soak), so the elapsed-bound
        // result is absorbed; the park itself — arming the one-shot and
        // being woken by it — is the behaviour under test.
        let mut scratch = [0u8; 1];
        let _ = Stdin.read_timeout(&mut scratch, CYCLE_PARK_NANOS);
        for_each_process(transport, false, |_| Ok(WalkStep::Continue))
            .map_err(|_| "memsoak: self process-list walk failed")?;
        Ok(())
    }

    /// The bytes the kernel's caches could give back.
    fn cached(transport: &dyn Transport) -> Result<u64, &'static str> {
        let mut held = 0u64;
        for_each_cache_ledger(transport, |row| {
            held = held.saturating_add(reclaimable_bytes(row));
            Ok(WalkStep::Continue)
        })
        .map_err(|_| "memsoak: CACHE_LEDGERS walk failed")?;
        Ok(held)
    }

    /// Read the store's programs until the kernel caches [`CACHED_BYTES`],
    /// answering what it holds.
    fn fill_caches(transport: &dyn Transport) -> Result<u64, &'static str> {
        let store = tairix_rt::Dir::open(CACHED_STORE).map_err(|_| "memsoak: no program store")?;
        let listing = store
            .read_all()
            .map_err(|_| "memsoak: program store unreadable")?;
        let mut chunk = [0u8; 4096];
        for entry in DirEntries::new(&listing).flatten() {
            let Ok(program) = store
                .open_dir(entry.name)
                .and_then(|bundle| bundle.open_file(b"Run", tairix_abi::OpenFlags::READ))
            else {
                continue;
            };
            let mut at = 0u64;
            while let Ok(read @ 1..) = program.read_at(at, &mut chunk) {
                at += read as u64;
            }
            let held = cached(transport)?;
            if held >= CACHED_BYTES {
                return Ok(held);
            }
        }
        Err("memsoak: the kernel cached too little of the store to judge")
    }

    /// Have the kernel promise `len` bytes, and give them straight back.
    fn reserve(len: usize) -> Result<(), Errno> {
        let base = tairix_rt::mem_map(len, MapFlags::empty(), 0);
        let base = u64::try_from(base).map_err(|_| Errno::from_syscall(base))?;
        match tairix_rt::mem_unmap(base, len) {
            0 => Ok(()),
            refused => Err(Errno::from_syscall(refused)),
        }
    }

    /// Ask for more than is free: what the kernel's caches can make up must be
    /// met, and what nothing could meet must cost them nothing.
    fn squeeze(transport: &dyn Transport) -> Result<(), String> {
        let before = fill_caches(transport)?;
        let pressure =
            memory_pressure(transport).map_err(|_| "memsoak: MEMORY_PRESSURE query refused")?;
        let (within, beyond) =
            requests(&pressure, before).ok_or("memsoak: the machine is short already")?;
        let refused = reserve(beyond);
        let kept = cached(transport)?;
        if refused != Err(Errno::OutOfMemory) || kept < before / 2 {
            return Err(format!(
                "memsoak: {beyond} bytes, all there is, answered {refused:?}, \
                 the caches going from {before} to {kept}"
            ));
        }
        let met = reserve(within);
        let left = cached(transport)?;
        if met != Ok(()) || left >= kept {
            let free = memory_pressure(transport).map_or(0, |after| after.free_bytes);
            return Err(format!(
                "memsoak: {within} bytes, {} more than was free, answered {met:?}, \
                 the caches going from {kept} to {left} and what is free from {} to {free}",
                before / 2,
                pressure.free_bytes
            ));
        }
        Ok(())
    }

    /// Terminal failure: report the reason on standard error, then park
    /// forever off the run queue. This program must **never exit** on a
    /// failure — the consuming vertical arms its PASS chain on this
    /// process's audited `exit`, so failing loudly means parking until the
    /// harness times the run out with the reason in the transcript. The
    /// spin fallback runs only if even the park is refused (nothing better
    /// remains, and exiting would still be wrong).
    fn fail(reason: &str) -> ! {
        write_stderr_line(reason);
        let _ = tairix_rt::park_forever();
        loop {
            core::hint::spin_loop();
        }
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the
    /// runtime is set up and routes its return value through the `exit`
    /// syscall. Returns `0` only for a proven-stable soak and a met request;
    /// every other outcome diverges into [`fail`].
    fn main() -> i32 {
        let transport = IpcTransport;
        for _ in 0..WARMUP_CYCLES {
            if let Err(reason) = cycle(&transport) {
                fail(reason);
            }
        }
        let baseline = match sample(&transport) {
            Ok(value) => value,
            Err(reason) => fail(reason),
        };
        for _ in 0..MEASURED_CYCLES {
            if let Err(reason) = cycle(&transport) {
                fail(reason);
            }
        }
        let final_free = match sample(&transport) {
            Ok(value) => value,
            Err(reason) => fail(reason),
        };
        let outcome = verdict(baseline, final_free);
        let line = report_line(outcome, baseline, final_free);
        match outcome {
            Verdict::Stable => {
                if let Err(reason) = squeeze(&transport) {
                    fail(&reason);
                }
                if Stdout.write_all(line.as_bytes()).is_err() {
                    // A PASS the transcript never carried is not a PASS the
                    // vertical may act on: park rather than exit.
                    fail("memsoak: report write failed");
                }
                0
            }
            Verdict::Drifted => fail(line.trim_end()),
        }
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
