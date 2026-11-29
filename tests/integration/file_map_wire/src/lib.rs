//! What the file-mapping vertical's kernel serves and its program
//! (`tests/integration/file_map_program`) probes: the one fixture file and
//! the roles of the one program image.
//!
//! The fixture is three whole pages and a tail, so a mapping of it spans four
//! pages and the last straddles end of file; its bytes hash their offsets, so a
//! page served at the wrong offset does not match its probe, with a copy of the
//! file's own path spliced in at the start of a page the `verify` role hands
//! `fs_open` untouched.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_abi::PAGE_SIZE;

/// The page size, in the width offsets are measured in.
const PAGE: u64 = PAGE_SIZE as u64;

/// The program's name: the first word of every role's argument vector.
pub const PROGRAM: &[u8] = b"fm";

/// The path the filesystem double serves the fixture under.
pub const FILE_PATH: &str = "/data/fixture.bin";

/// The fixture's length in bytes: three whole pages and a 1234-byte tail.
const FILE_BYTES: usize = 3 * PAGE_SIZE + 1234;

/// The fixture's length, in the width offsets are measured in.
pub const FILE_LEN: u64 = FILE_BYTES as u64;

/// Where the copy of [`FILE_PATH`] starts: page 2, which the `verify` role
/// never probes before handing it to the kernel.
pub const PATH_OFFSET: u64 = 2 * PAGE;

/// The interior probe: in page 1, neither the first page, the path page nor
/// the end-of-file page.
pub const INTERIOR_OFFSET: u64 = PAGE + 17;

const _: () = {
    assert!(
        PATH_OFFSET.is_multiple_of(PAGE),
        "the path copy starts a page"
    );
    assert!(
        INTERIOR_OFFSET > PAGE && INTERIOR_OFFSET < 2 * PAGE,
        "the interior probe sits in page 1"
    );
    assert!(
        FILE_LEN / PAGE == 3 && !FILE_LEN.is_multiple_of(PAGE),
        "the last page straddles end of file"
    );
    assert!(PATH_OFFSET + (FILE_PATH.len() as u64) < FILE_LEN);
};

/// The fixture's byte at `offset`, below [`FILE_LEN`].
#[must_use]
pub const fn byte_at(offset: u64) -> u8 {
    let path = FILE_PATH.as_bytes();
    let into_path = offset.wrapping_sub(PATH_OFFSET);
    if offset >= PATH_OFFSET && into_path < path.len() as u64 {
        // Below the path's length, so it is a `usize`.
        #[allow(clippy::cast_possible_truncation)]
        let at = into_path as usize;
        path[at]
    } else {
        // The top byte of a multiplicative hash of the offset: no period a
        // page could share, where a pattern modulo 256 repeats every page.
        let [byte, ..] = offset
            .wrapping_add(7)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .to_be_bytes();
        byte
    }
}

/// The fixture's bytes.
pub static CONTENT: [u8; FILE_BYTES] = content();

const fn content() -> [u8; FILE_BYTES] {
    let mut bytes = [0; FILE_BYTES];
    let mut at = 0;
    while at < bytes.len() {
        bytes[at] = byte_at(at as u64);
        at += 1;
    }
    bytes
}

tairix_test_roles::roles! {
    /// A role the program image runs.
    pub enum Role {
        /// Spawns and reaps the other roles.
        Parent = "parent" at "/bin/fm-parent",
        /// Demand-faults and verifies the mapping, then unmaps it.
        Verify = "verify" at "/bin/fm-verify",
        /// Reads an unmapped mapping: fault-killed.
        Wild = "wild" at "/bin/fm-wild",
        /// Stores to a read-only mapping: fault-killed.
        Store = "store" at "/bin/fm-store",
    }
}

#[cfg(test)]
mod tests {
    use super::{byte_at, CONTENT, FILE_LEN, FILE_PATH, PATH_OFFSET};

    #[test]
    fn the_content_carries_its_path_where_the_verify_role_reads_it() {
        assert_eq!(u64::try_from(CONTENT.len()), Ok(FILE_LEN));
        let at = usize::try_from(PATH_OFFSET).unwrap();
        assert_eq!(&CONTENT[at..at + FILE_PATH.len()], FILE_PATH.as_bytes());
        assert_eq!(CONTENT[at - 1], byte_at(PATH_OFFSET - 1));
    }

    #[test]
    fn each_probe_tells_its_page_from_every_other() {
        let page = super::PAGE;
        for probe in [0, super::INTERIOR_OFFSET, FILE_LEN - 1] {
            let within = probe % page;
            for other in 0..FILE_LEN.div_ceil(page) {
                let elsewhere = other * page + within;
                if elsewhere != probe && elsewhere < FILE_LEN {
                    assert_ne!(byte_at(probe), byte_at(elsewhere), "{probe} {elsewhere}");
                }
            }
        }
    }

    #[test]
    fn no_page_reads_as_another() {
        let page = tairix_abi::PAGE_SIZE;
        for first in 0..3 {
            for second in first + 1..3 {
                assert_ne!(
                    CONTENT[first * page..first * page + 64],
                    CONTENT[second * page..second * page + 64]
                );
            }
        }
    }
}
