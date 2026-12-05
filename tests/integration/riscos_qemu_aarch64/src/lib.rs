//! The TAIRiX Bridge vertical's shared contract: the bundle the guest
//! attributes the launch to, and the records a session's start and end are
//! logged under, each generated from the bridge's own definition.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

include!(concat!(env!("OUT_DIR"), "/bridge.rs"));
