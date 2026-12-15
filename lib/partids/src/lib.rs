//! Part identities: the device-tree `compatible` of each part that an
//! architecture port finds in order to describe it — a DMA window, a register
//! block, a pin mux the firmware's tables leave out — and that the part's own
//! driver binds by, with the resource names and extents both sides read, and
//! the place of a status register a translation unit reads of its own master
//! and that master's driver reads too. Each is defined here once, so the
//! node a port describes and the node its driver matches cannot drift apart.
//! The identities the `VideoCore` mailbox's admission tables name live with
//! those tables in `lib/vcmailbox`.

#![no_std]
#![forbid(unsafe_code)]

/// Declares a module's identities and, for the tests, the list of them all.
macro_rules! identities {
    ($($(#[$doc:meta])* $name:ident = $value:literal;)*) => {
        $($(#[$doc])* pub const $name: &[u8] = $value;)*

        #[cfg(test)]
        pub(crate) const ALL: &[&[u8]] = &[$($name),*];
    };
}

pub mod bcm2711;
pub mod pc;

#[cfg(test)]
mod tests;
