//! What the parser-sandbox vertical's kernel registers and its program
//! (`tests/integration/sandbox_program`) spawns: the registry path of each
//! worker. The seam's launchers pass `[path, marker]`, so the path, not a
//! word of its own, selects what the program serves as.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The parent, and the decode worker the seam spawns from it.
pub const SBX: &str = "/bin/sbx";
/// A worker that exits without serving: the simulated parser crash.
pub const DIE: &str = "/bin/sbx-die";
/// A worker that probes the sandbox syscall wall.
pub const PROBE: &str = "/bin/sbx-probe";
/// A worker that serves the duplex session.
pub const SESSION: &str = "/bin/sbx-session";
/// A worker that echoes a stream and dies on the crash frame.
pub const STREAM: &str = "/bin/sbx-stream";
/// A worker that never answers and never exits.
pub const HANG: &str = "/bin/sbx-hang";
/// A worker that maps as many bytes as a request names.
pub const HOG: &str = "/bin/sbx-hog";

/// Every path the kernel registers the program under.
pub const PATHS: [&str; 7] = [SBX, DIE, PROBE, SESSION, STREAM, HANG, HOG];

#[cfg(test)]
mod tests {
    use super::PATHS;

    #[test]
    fn every_path_is_its_own() {
        for (index, path) in PATHS.iter().enumerate() {
            assert!(!PATHS[index + 1..].contains(path), "{path}");
        }
    }
}
