//! `plans/PI.md` P2: the aarch64 console base is discovered from the firmware
//! device tree at runtime, not hard-wired. The kernel poisons the console,
//! reads the `virt` tree (embedded at build time, since QEMU's `-kernel` hands
//! an aarch64 ELF none), and passes only where discovery pointed the console
//! at the PL011 the tree advertises and the transcript then reaches it.
//!
//! It runs on `virt` because QEMU's `raspi*` models hand the kernel no tree;
//! the Pi's own console is host-tested against the `raspi_like_arm` fixture
//! and is an on-metal acceptance item (`plans/PI.md` Arc C).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::console::{self, ConsoleModel};
    use tairix_arch_aarch64::fdt::Fdt;
    use tairix_itest_port_kernel::{fail, note, pass, Boot};

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    /// A console base nothing lives at, set before discovery so a print after
    /// it proves discovery moved the base.
    const POISON_BASE: usize = 0xdead_0000;

    tairix_itest_finisher::failure_table! {
        /// Why console discovery failed.
        enum Step {
            /// The embedded tree did not parse.
            Tree = 1 => "the virt device tree did not parse",
            /// The tree named no console the port speaks.
            NotDiscovered = 2 => "the device tree named no console the port speaks",
            /// The base kept the poison.
            Poisoned = 3 => "the console base kept its poisoned value",
            /// The console is not the tree's PL011.
            NotTheTreesConsole = 4 => "the console does not point at the PL011 the tree advertises",
        }
    }

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// Poison the console, discover it, and check it is the tree's PL011.
    fn main(_boot: Boot) -> ! {
        // The mini-UART model too, so the model is proven discovered as well.
        console::configure(POISON_BASE, ConsoleModel::MiniUart);
        let Ok(tree) = Fdt::new(DTB_BLOB) else {
            fail(Step::Tree)
        };
        let Some(found) = console::configure_from_fdt(&tree) else {
            fail(Step::NotDiscovered)
        };
        let (base, model) = console::current();
        if base == POISON_BASE {
            fail(Step::Poisoned);
        }
        if model != ConsoleModel::Pl011 || base as u64 != found.base {
            fail(Step::NotTheTreesConsole);
        }
        // Every line from here goes out through the discovered console.
        note("the console was configured from the device tree");
        pass("the discovered console base is printable")
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
