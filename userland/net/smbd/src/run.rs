//! The `smbd` `Run` binary: the front, or a child role it re-enters.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    fn main() -> i32 {
        tairix_smbd::rt::main()
    }

    tairix_rt::entry!(main);
}

// The host builds the library alone; every role's logic is tested there.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
