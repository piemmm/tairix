//! `plans/PI.md` design B and `plans/DISPLAY.md` D7d QEMU integration test:
//! the production aarch64 boot as a display world — a ramfb display, a virtio
//! keyboard and mouse, and a planted encrypted-root disk whose `/System` store
//! carries the signed input-driver and display-service bundles. The run passes
//! once the autoloaded drivers have delivered a key and a pointer event, the
//! passphrase typed at the keyboard has unlocked the root, the display service
//! has bound its reserved endpoint, and the scripted desktop session has run
//! the typed `sleep` and, after a `Ctrl-C` ended it, `true` — each witness
//! attributed to its own subject (`plans/APPWIN.md` AW3, AW4, `plans/PTY.md`).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel;

#[cfg(not(itest_aarch64))]
fn main() {}
