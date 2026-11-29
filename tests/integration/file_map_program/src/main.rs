//! M1 demand-paged file-mapping fixture: a minimal, separately-linked
//! pure-Rust user-mode program built once and driven in four argv-selected
//! roles.
//!
//! The file-mapping vertical (`tests/integration/file_map_vertical`)
//! registers this one `rxe` under each role's path and word
//! (`tairix_rt::arg(1)`) and spawns the **parent** role through the
//! production spawn path (`docs/src/architecture/memory.md` §7o):
//!
//! * **`parent`** — spawns the three child roles below through the
//!   production `spawn` syscall and reaps each through the production
//!   blocking `wait`, asserting `verify` exits `0` and `wild` / `store`
//!   are fault-killed with exit code 139 (`128 + SIGSEGV`). Exits `0` only
//!   when all three children behaved.
//! * **`verify`** — opens the fixture file, `file_map`s it whole, closes the
//!   descriptor (the mapping's identity snapshot must survive the close),
//!   demand-faults the first byte, an interior page, and the end-of-file
//!   straddle page (asserting the file bytes and the zero fill past end of
//!   file), passes an **untouched** mapped page as a syscall buffer (the
//!   `fs_open` path string — the copy-path fault-resolution proof), unmaps,
//!   and exits `0`. Every failure exits with a distinct diagnostic code.
//! * **`wild`** — maps and unmaps the fixture, then reads the unmapped base:
//!   the access must fault-kill the task (exit 139 observed by the parent).
//!   Surviving the access is a distinct non-zero exit.
//! * **`store`** — maps the fixture, demand-faults the first page resident,
//!   then stores to it: file mappings are read-only, so the write fault must
//!   kill the task (exit 139), never spin retrying a resident-page write.
//!
//! The fixture's path, geometry and bytes, and the roles, are
//! `tairix_test_file_map_wire`'s, which the kernel-side filesystem double
//! serves from too, so the two can never disagree.
//!
//! It is a **pure-Rust** program: it links the Rust userland runtime
//! `tairix-rt` (`_start`, stack canary, panic handler, syscall wrappers),
//! never the C ABI. Built position-independent and converted to an `rxe`
//! blob by the consuming test's build script. On the host it is an inert
//! stub so `cargo build --workspace`, clippy, and fmt still cover the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
#[cfg(freestanding)]
mod program {
    use tairix_abi::{OpenFlags, FAULT_EXIT_STATUS, PAGE_SIZE};
    use tairix_test_file_map_wire::{byte_at, Role, FILE_LEN, INTERIOR_OFFSET, PATH_OFFSET};
    use tairix_test_program_support::run_children;

    /// The page size, in the width offsets are measured in.
    const PAGE: u64 = PAGE_SIZE as u64;

    /// The fixture's path, as the bytes `fs_open` takes.
    const FILE_PATH: &[u8] = tairix_test_file_map_wire::FILE_PATH.as_bytes();

    /// The fixture's first byte.
    const BYTE_FIRST: u8 = byte_at(0);

    /// The fixture's byte at [`INTERIOR_OFFSET`].
    const BYTE_INTERIOR: u8 = byte_at(INTERIOR_OFFSET);

    /// The fixture's last byte, in the end-of-file straddle page.
    const BYTE_LAST: u8 = byte_at(FILE_LEN - 1);

    /// Read one mapped byte through a volatile load, so the demand fault the
    /// probe exists to trigger is never optimised away.
    ///
    /// # Safety
    ///
    /// `va` must lie inside a region `file_map` returned and that has not
    /// been unmapped (the `wild` role violates this deliberately — that read
    /// is the point of the role and is expected to fault-kill the task).
    unsafe fn probe(va: u64) -> u8 {
        // SAFETY: the caller upholds the contract above.
        unsafe { (va as *const u8).read_volatile() }
    }

    /// The `verify` role body. Returns `0` on success or a distinct
    /// diagnostic exit code per failure site.
    fn verify() -> i32 {
        let Ok(fd) = u32::try_from(tairix_rt::fs_open(FILE_PATH, OpenFlags::READ, 0)) else {
            return 20;
        };
        let base = tairix_rt::file_map(fd, 0, FILE_LEN);
        if base <= 0 {
            return 21;
        }
        // Checked positive above: the syscall returned a user VA.
        let base = base.cast_unsigned();
        // The mapping's identity snapshot must survive the descriptor: close
        // it before any page is faulted in.
        if tairix_rt::fs_close(fd) != 0 {
            return 22;
        }
        // First byte (the region's first page).
        // SAFETY: `base` maps `FILE_LEN` bytes and offset 0 is inside it.
        if unsafe { probe(base) } != BYTE_FIRST {
            return 23;
        }
        // An interior page.
        // SAFETY: `INTERIOR_OFFSET < FILE_LEN`, checked where both are defined.
        if unsafe { probe(base + INTERIOR_OFFSET) } != BYTE_INTERIOR {
            return 24;
        }
        // The end-of-file straddle page: the last file byte, and the zero
        // fill past end of file inside the same mapped page.
        // SAFETY: `FILE_LEN - 1` is the last mapped file byte.
        if unsafe { probe(base + FILE_LEN - 1) } != BYTE_LAST {
            return 25;
        }
        let straddle_pages = FILE_LEN.div_ceil(PAGE);
        let past_eof = FILE_LEN; // First byte past end of file.
        if past_eof < straddle_pages * PAGE {
            // SAFETY: `past_eof` is inside the last mapped page (the page is
            // whole even though the file ends inside it).
            if unsafe { probe(base + past_eof) } != 0 {
                return 26;
            }
        }
        // Copy-path proof: hand the kernel an **untouched** mapped page as a
        // syscall buffer. The fixture carries a copy of its own path at
        // `PATH_OFFSET` (page-aligned, not probed above), so `fs_open` must
        // resolve the copy-in fault against the live file region and read
        // the path out of the demand-paged bytes.
        let path_in_map =
            // SAFETY: `[PATH_OFFSET, PATH_OFFSET + FILE_PATH.len())` lies
            // wholly inside the mapping (checked where both are defined) and the
            // page has not been touched, so the kernel copy-in takes the
            // fault this probe exists to prove resolvable.
            unsafe { core::slice::from_raw_parts((base + PATH_OFFSET) as *const u8, FILE_PATH.len()) };
        let Ok(fd2) = u32::try_from(tairix_rt::fs_open(path_in_map, OpenFlags::READ, 0)) else {
            return 27;
        };
        if tairix_rt::fs_close(fd2) != 0 {
            return 28;
        }
        if tairix_rt::file_unmap(base, FILE_LEN) != 0 {
            return 29;
        }
        0
    }

    /// The `wild` role body: map, unmap, then read the torn-down base. The
    /// read must fault-kill the task (exit 139); every return here is a
    /// distinct failure the parent will surface.
    fn wild() -> i32 {
        let Ok(fd) = u32::try_from(tairix_rt::fs_open(FILE_PATH, OpenFlags::READ, 0)) else {
            return 40;
        };
        let base = tairix_rt::file_map(fd, 0, FILE_LEN);
        if base <= 0 {
            return 41;
        }
        // Checked positive above: the syscall returned a user VA.
        let base = base.cast_unsigned();
        if tairix_rt::file_unmap(base, FILE_LEN) != 0 {
            return 42;
        }
        // SAFETY contract deliberately violated: the region was just
        // unmapped, so this read must take an unresolvable fault and the
        // kernel must kill the task. Surviving it is the defect this role
        // exists to catch.
        let _ = unsafe { probe(base) };
        43
    }

    /// The `store` role body: map, fault the first page resident, then store
    /// to it. File mappings are read-only, so the write must fault-kill the
    /// task (exit 139) — never resolve, and never spin retrying.
    fn store() -> i32 {
        let Ok(fd) = u32::try_from(tairix_rt::fs_open(FILE_PATH, OpenFlags::READ, 0)) else {
            return 50;
        };
        let base = tairix_rt::file_map(fd, 0, FILE_LEN);
        if base <= 0 {
            return 51;
        }
        // Checked positive above: the syscall returned a user VA.
        let base = base.cast_unsigned();
        // Fault the page resident first, so the store below exercises the
        // resident-page write-fault gate, not the not-yet-backed path.
        // SAFETY: offset 0 is inside the live mapping.
        if unsafe { probe(base) } != BYTE_FIRST {
            return 52;
        }
        // SAFETY contract deliberately violated: the mapping is read-only,
        // so this store must take a write fault the kernel refuses to
        // resolve, killing the task. Surviving it is the defect this role
        // exists to catch.
        unsafe { (base as *mut u8).write_volatile(0xEE) };
        53
    }

    /// The `parent` role body: drive the three children through the
    /// production spawn + wait path and assert their exit statuses.
    fn parent() -> i32 {
        run_children(
            10,
            &[
                (Role::Verify.path(), 0),
                (Role::Wild.path(), FAULT_EXIT_STATUS),
                (Role::Store.path(), FAULT_EXIT_STATUS),
            ],
        )
    }

    /// Program entry point: dispatch on the role word the registry row
    /// pinned (`arg(1)`). An absent or unknown role is a wiring defect and a
    /// distinct failure code (fail closed, never a default role).
    fn main() -> i32 {
        match tairix_rt::arg(1).and_then(Role::of_word) {
            Some(Role::Parent) => parent(),
            Some(Role::Verify) => verify(),
            Some(Role::Wild) => wild(),
            Some(Role::Store) => store(),
            None => 5,
        }
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the freestanding
// `tairix-rt` entry path is not compiled, so this inert `main` keeps the
// crate building under the host tooling. It performs no I/O.
#[cfg(not(freestanding))]
fn main() {}
